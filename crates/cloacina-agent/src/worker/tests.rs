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

//! The unit tests of `worker`.

use super::*;
use cloacina_fleet_protocol::{AGENT_PROTOCOL_VERSION, ArtifactRef, FailureClassification};

/// What a test job does in place of a packaged task.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum TestAction {
    /// Return the process id, the arguments, the environment and whether
    /// the secret `name` resolves to `value`.
    Report { secret: Option<(String, String)> },
    /// Take and touch `bytes` of memory, then block for `hold_ms`.
    Allocate { bytes: u64, hold_ms: u64 },
    /// `Allocate` before the worker writes `Started`, as a package load
    /// does (CLOACINA-T-1505).
    Load { bytes: u64, hold_ms: u64 },
    /// Block the thread for `ms`, as a data task does.
    Block { ms: u64 },
    /// Start `sleep 300`, write its pid to `pid_file`, then block.
    StartChild { pid_file: PathBuf, ms: u64 },
    /// End the process with no result.
    Crash,
    /// Write a file named `file` in the temporary directory.
    WriteTemp { file: String },
    /// Set the environment variable `name` to `value`.
    SetEnv { name: String, value: String },
    /// CLOACINA-T-1091: write `stdout` with `print!`, `stderr` with
    /// `eprint!` and `c_stdout` with C `printf` (buffered). Then fail
    /// when `fail`, else block for `block_ms` (0: succeed at once).
    Print {
        stdout: String,
        stderr: String,
        #[serde(default)]
        c_stdout: String,
        fail: bool,
        block_ms: u64,
    },
    /// CLOACINA-T-1252: try the ways into the parent process (the agent),
    /// and say for each whether the kernel let it through. Say whether
    /// this worker is dumpable, and whether a descriptor of `marker` came
    /// in from the parent. `ptrace` also tries `PTRACE_SEIZE`.
    #[cfg(target_os = "linux")]
    ProbeAgent { marker: PathBuf, ptrace: bool },
    /// CLOACINA-T-1255: the `NoNewPrivs:` value of this worker's
    /// `/proc/self/status`.
    #[cfg(target_os = "linux")]
    NoNewPrivs,
}

/// Runs a test action. `run_job` calls it in place of the package load.
pub(crate) async fn run_test_action(
    action: TestAction,
    secrets: Option<Arc<dyn cloacina::SecretResolver>>,
) -> AgentOutcome {
    let ok = |context: serde_json::Value| AgentOutcome::Success {
        context,
        removed_keys: Vec::new(),
    };
    match action {
        TestAction::Report { secret } => {
            let secret_ok = match (secret, secrets) {
                (Some((name, value)), Some(resolver)) => resolver
                    .resolve(&name)
                    .await
                    .is_ok_and(|fields| fields.values().any(|v| *v == value)),
                _ => false,
            };
            ok(serde_json::json!({
                "pid": std::process::id(),
                "args": std::env::args().collect::<Vec<_>>(),
                "env": std::env::vars().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
                "secret_ok": secret_ok,
                "tmpdir": std::env::temp_dir(),
                "tmp_files": std::fs::read_dir(std::env::temp_dir())
                    .map(|entries| entries
                        .flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect::<Vec<_>>())
                    .unwrap_or_default(),
            }))
        }
        TestAction::WriteTemp { file } => {
            std::fs::write(std::env::temp_dir().join(file), "left by a job").unwrap();
            ok(serde_json::json!({ "pid": std::process::id() }))
        }
        TestAction::SetEnv { name, value } => {
            // SAFETY: a test job; no other thread of the worker reads
            // the environment while it runs.
            unsafe { std::env::set_var(name, value) };
            ok(serde_json::json!({ "pid": std::process::id() }))
        }
        TestAction::Allocate { bytes, hold_ms } | TestAction::Load { bytes, hold_ms } => {
            let mut block = vec![0u8; bytes as usize];
            for at in (0..block.len()).step_by(4096) {
                block[at] = 1;
            }
            std::thread::sleep(Duration::from_millis(hold_ms));
            ok(serde_json::json!({ "pid": std::process::id(), "sum": block[0] }))
        }
        TestAction::Block { ms } => {
            std::thread::sleep(Duration::from_millis(ms));
            ok(serde_json::json!({ "pid": std::process::id() }))
        }
        TestAction::StartChild { pid_file, ms } => {
            // Left running on purpose: the test checks that the agent
            // kills what a task started.
            #[allow(clippy::zombie_processes)]
            let child = std::process::Command::new("sleep")
                .arg("300")
                .spawn()
                .expect("start sleep");
            std::fs::write(&pid_file, child.id().to_string()).expect("write the pid");
            std::thread::sleep(Duration::from_millis(ms));
            ok(serde_json::json!({ "pid": std::process::id() }))
        }
        TestAction::Crash => std::process::abort(),
        TestAction::Print {
            stdout,
            stderr,
            c_stdout,
            fail,
            block_ms,
        } => {
            print!("{stdout}");
            eprint!("{stderr}");
            if !c_stdout.is_empty() {
                let text = std::ffi::CString::new(c_stdout).unwrap();
                // SAFETY: a NUL-terminated string and a "%s" format.
                unsafe {
                    libc::printf(c"%s".as_ptr(), text.as_ptr());
                }
            }
            if block_ms > 0 {
                std::thread::sleep(Duration::from_millis(block_ms));
            }
            if fail {
                AgentOutcome::Failure {
                    message: "printed and failed".into(),
                    classification: FailureClassification::TaskError,
                    retry_hint: None,
                }
            } else {
                ok(serde_json::json!({ "pid": std::process::id() }))
            }
        }
        #[cfg(target_os = "linux")]
        TestAction::ProbeAgent { marker, ptrace } => {
            // SAFETY: `getppid` has no preconditions.
            let parent = unsafe { libc::getppid() };
            let said = |r: std::io::Result<()>| match r {
                Ok(()) => "opened".to_string(),
                Err(e) => format!("refused: {e}"),
            };
            let mem = said(std::fs::File::open(format!("/proc/{parent}/mem")).map(drop));
            let environ = said(std::fs::read(format!("/proc/{parent}/environ")).map(drop));
            let fd = said(std::fs::read_dir(format!("/proc/{parent}/fd")).map(drop));
            let ptrace = if ptrace {
                // SAFETY: `PTRACE_SEIZE` takes no pointer. It does not stop
                // the parent; the kernel detaches when this worker ends.
                let got = unsafe {
                    libc::ptrace(
                        libc::PTRACE_SEIZE,
                        parent,
                        std::ptr::null_mut::<libc::c_void>(),
                        std::ptr::null_mut::<libc::c_void>(),
                    )
                };
                if got == 0 {
                    "attached".to_string()
                } else {
                    format!("refused: {}", std::io::Error::last_os_error())
                }
            } else {
                "not tried".to_string()
            };
            // SAFETY: `prctl` with integer arguments.
            let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
            let marker_inherited = std::fs::read_dir("/proc/self/fd")
                .map(|entries| {
                    entries
                        .flatten()
                        .any(|e| std::fs::read_link(e.path()).is_ok_and(|to| to == marker))
                })
                .unwrap_or(false);
            ok(serde_json::json!({
                "parent": parent,
                "mem": mem,
                "environ": environ,
                "fd": fd,
                "ptrace": ptrace,
                "dumpable": dumpable,
                "marker_inherited": marker_inherited,
            }))
        }
        #[cfg(target_os = "linux")]
        TestAction::NoNewPrivs => ok(serde_json::json!({
            "no_new_privs": no_new_privs_of_self(),
        })),
    }
}

/// The `NoNewPrivs:` value of the calling thread. `no_new_privs` is a
/// flag of each thread, and `/proc/self/status` shows the main thread.
/// The test worker runs `worker_main` on a test thread, not on the main
/// thread.
#[cfg(target_os = "linux")]
fn no_new_privs_of_self() -> Option<String> {
    std::fs::read_to_string("/proc/thread-self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("NoNewPrivs:"))
        .map(|value| value.trim().to_string())
}

const CHILD_ENV: &str = "CLOACINA_AGENT_TEST_WORKER";
/// A file the test worker writes its stdout and stderr to, in place of
/// the output pipe the agent reads (CLOACINA-T-1158). The test reads it
/// as the host log.
const CHILD_LOG_ENV: &str = "CLOACINA_AGENT_TEST_WORKER_LOG";

/// The worker of the tests: the test binary runs this one test again as
/// a child, and the test turns into a worker.
#[cfg(unix)]
#[test]
fn worker_child_entry() {
    if std::env::var_os(CHILD_ENV).is_some() {
        if let Some(path) = std::env::var_os(CHILD_LOG_ENV) {
            use std::os::fd::AsRawFd;
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .expect("open the host log of the test");
            // SAFETY: `dup2` onto this process's own stdout and stderr.
            unsafe {
                libc::dup2(log.as_raw_fd(), 1);
                libc::dup2(log.as_raw_fd(), 2);
            }
        }
        worker_main();
    }
}

fn tempdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cloacina-agent-worker-test-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Settings whose worker is this test binary.
pub(crate) fn test_settings(name: &str, watchdog: Arc<Watchdog>) -> WorkerSettings {
    WorkerSettings {
        program: std::env::current_exe().unwrap(),
        args: [
            "--exact",
            "worker::tests::worker_child_entry",
            "--nocapture",
            "--test-threads=1",
        ]
        .map(str::to_string)
        .to_vec(),
        env: vec![(CHILD_ENV.to_string(), "1".to_string())],
        watchdog,
        ..WorkerSettings::unlimited(tempdir(name))
    }
}

fn fast_watchdog(agent: AgentMemory) -> Arc<Watchdog> {
    Watchdog::with_interval(agent, Duration::from_millis(50))
}

pub(crate) fn job(name: &str, action: TestAction) -> WorkerJob {
    WorkerJob {
        packet: WorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: format!("task-{name}"),
            workflow_execution_id: "w1".into(),
            task_name: format!("public::pkg::wf::{name}"),
            attempt: 1,
            context: serde_json::json!({}),
            artifact: ArtifactRef {
                digest: "none".into(),
                fetch_url: "/none".into(),
                build_target_triple: cloacina_fleet_protocol::host_target_triple(),
            },
            timeout_seconds: 60,
            tenant_id: None,
            language: Some("rust".into()),
            wrapped_secrets: Vec::new(),
            secret_key_id: None,
            workflow_secret_refs: Vec::new(),
            dispatch_id: Some(format!("dispatch-{name}")),
            pool: None,
            cpu_millis: None,
            memory_bytes: None,
            inline: false,
            output_max_bytes: None,
        },
        secrets: HashMap::new(),
        package: PreparedPackage {
            digest: "none".into(),
            library: None,
            source_archive: None,
            vendored_set: None,
            providers: Providers::None,
        },
        work_dir: PathBuf::new(),
        log_format: "text".into(),
        max_unpacked_bytes: 1 << 20,
        output_end: None,
        warm_up: false,
        test_action: Some(action),
    }
}

fn success(end: PacketEnd) -> serde_json::Value {
    match end {
        PacketEnd::Report(AgentOutcome::Success { context, .. }) => context,
        other => panic!("expected a success, got {other:?}"),
    }
}

fn failure(end: PacketEnd) -> (FailureClassification, String) {
    match end {
        PacketEnd::Report(AgentOutcome::Failure {
            message,
            classification,
            ..
        }) => (classification, message),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[cfg(unix)]
fn is_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// The pid a `StartChild` job wrote, once it is there.
#[cfg(unix)]
async fn read_pid(pid_file: &std::path::Path) -> u32 {
    for _ in 0..200 {
        if let Some(pid) = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|t| t.trim().parse().ok())
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the job did not write {pid_file:?}");
}

// ── A task runs in a worker; an inline task runs in the agent ─────────

#[cfg(unix)]
#[tokio::test]
async fn a_task_runs_in_a_worker_process_and_an_inline_task_in_the_agent() {
    let settings = test_settings("pid", fast_watchdog(AgentMemory::Unknown));
    let here = u64::from(std::process::id());

    let in_worker = success(
        run_here_or_in_worker(
            job("pid-worker", TestAction::Report { secret: None }),
            &settings,
        )
        .await,
    );
    assert_ne!(
        in_worker["pid"].as_u64().unwrap(),
        here,
        "a worker process ran it"
    );

    let mut inline = job("pid-inline", TestAction::Report { secret: None });
    inline.packet.inline = true;
    let in_agent = success(run_here_or_in_worker(inline, &settings).await);
    assert_eq!(
        in_agent["pid"].as_u64().unwrap(),
        here,
        "the agent process ran it"
    );
}

// ── A real package: a Python task, loaded and run by the worker ───────

/// Pack a Python source package with one task, `report`, that puts its
/// process id in the context. Returns the fetched-package record and the
/// full name of the task.
fn python_package(dir: &std::path::Path) -> (PreparedPackage, String) {
    let source = dir.join("t1028-py");
    std::fs::create_dir_all(source.join("workflow/t1028_py")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        "[package]\nname = \"t1028-py\"\nversion = \"0.1.0\"\n\
         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
         extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"t1028_py\"\n\
         language = \"python\"\ndescription = \"worker test\"\n\
         entry_module = \"t1028_py.tasks\"\n",
    )
    .unwrap();
    std::fs::write(source.join("workflow/t1028_py/__init__.py"), "").unwrap();
    std::fs::write(
        source.join("workflow/t1028_py/tasks.py"),
        "import os\nimport cloaca\n\n\n@cloaca.task(dependencies=[])\n\
         def report(context):\n    context.set(\"pid\", os.getpid())\n    return context\n",
    )
    .unwrap();
    let archive = dir.join("t1028-py.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    (
        PreparedPackage {
            digest: format!("t1028-py-{}", std::process::id()),
            library: None,
            source_archive: Some(archive),
            vendored_set: None,
            providers: Providers::None,
        },
        "public::t1028-py::t1028_py::report".to_string(),
    )
}

fn python_job(name: &str, package: &PreparedPackage, task: &str) -> WorkerJob {
    let mut one = job(name, TestAction::Crash);
    one.test_action = None;
    one.package = package.clone();
    one.packet.language = Some("python".into());
    one.packet.task_name = task.to_string();
    one.max_unpacked_bytes =
        cloacina::cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES;
    one
}

/// The whole path with a real package. The worker unpacks a Python
/// package into a directory of its own, starts the interpreter, imports
/// the module and runs the task. The same package with the mark inline
/// runs in this process.
#[cfg(unix)]
#[tokio::test]
async fn a_python_task_runs_in_a_worker_and_inline_in_the_agent() {
    let settings = test_settings("python", fast_watchdog(AgentMemory::Unknown));
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let (package, task) = python_package(&settings.work_root);
    let here = u64::from(std::process::id());

    let got =
        success(run_here_or_in_worker(python_job("py-worker", &package, &task), &settings).await);
    assert_ne!(
        got["pid"].as_u64().unwrap(),
        here,
        "a worker process ran it"
    );
    // Only the package files are left: the worker's directory is gone.
    let left: Vec<_> = std::fs::read_dir(&settings.work_root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        left.iter().all(|name| name.starts_with("t1028-py")),
        "{left:?}"
    );

    cloacina_python::install();
    let mut inline = python_job("py-inline", &package, &task);
    inline.packet.inline = true;
    inline.work_dir = settings.work_root.join("t1028-py-inline");
    let got = success(run_here_or_in_worker(inline, &settings).await);
    assert_eq!(
        got["pid"].as_u64().unwrap(),
        here,
        "the agent process ran it"
    );
}

// ── Secrets reach the task and are not in arguments or environment ────

#[cfg(unix)]
#[tokio::test]
async fn a_secret_reaches_the_task_and_is_not_in_the_workers_arguments_or_environment() {
    const VALUE: &str = "s3cr3t-value-of-t-1028";
    let settings = test_settings("secret", fast_watchdog(AgentMemory::Unknown));
    let mut with_secret = job(
        "secret",
        TestAction::Report {
            secret: Some(("warehouse".into(), VALUE.into())),
        },
    );
    with_secret.secrets.insert(
        "warehouse".into(),
        [("password".to_string(), VALUE.to_string())].into(),
    );
    let got = success(run_here_or_in_worker(with_secret, &settings).await);
    assert_eq!(got["secret_ok"], true, "the task read its secret");
    let listed = format!("{} {}", got["args"], got["env"]);
    assert!(
        !listed.contains(VALUE),
        "the secret is in args or env: {listed}"
    );
    // The worker's temporary directory is its own, and is gone after.
    let tmp = PathBuf::from(got["tmpdir"].as_str().unwrap());
    assert!(tmp.starts_with(&settings.work_root), "{tmp:?}");
    assert!(!tmp.exists(), "the worker's directory is removed");
}

// ── CLOACINA-T-1252: a worker cannot reach into its agent ────────────

/// A task in a worker has the agent's user id. The test runs itself
/// again as a child that plays the agent, so this test process keeps its
/// own state. The child lets any process trace it (`PR_SET_PTRACER_ANY`).
/// A host with the default of Yama lets only an ancestor trace, and a pod
/// usually has no Yama.
///
/// So the first worker shows the defect: it opens the child's
/// `/proc/<pid>/mem`. Then the child runs the agent's guard, and the
/// kernel refuses each way in to a second worker. The test skips as root,
/// because there `CAP_SYS_PTRACE` passes the kernel's check.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_cannot_open_its_agents_memory() {
    const AGENT: &str = "CLOACINA_AGENT_TEST_PROBE_AGENT";
    const DONE: &str = "agent child: the guarded agent refused its worker";
    if std::env::var_os(AGENT).is_none() {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: as root, CAP_SYS_PTRACE passes the kernel's check");
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "worker::tests::a_worker_cannot_open_its_agents_memory",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(AGENT, "1")
            .output()
            .expect("run the agent child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains(DONE),
            "agent child failed: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let yama = std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    // SAFETY: `prctl` with integer arguments. Without Yama it fails, and
    // nothing needs it.
    unsafe {
        libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0);
    }
    // A descriptor that is not close-on-exec, as native code in an
    // inline task could leave one.
    let dir = tempdir("probe-agent");
    let marker = dir.join("inherited-marker");
    std::fs::write(&marker, "marker").unwrap();
    let path = std::ffi::CString::new(marker.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path; the descriptor stays open on purpose.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY) };
    assert!(fd >= 0, "open the marker");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let settings = test_settings("probe-agent", fast_watchdog(AgentMemory::Unknown));
        let probe = |name: &str, ptrace: bool| {
            job(
                name,
                TestAction::ProbeAgent {
                    marker: marker.clone(),
                    ptrace,
                },
            )
        };

        if yama < 2 {
            let before = success(run_here_or_in_worker(probe("before", false), &settings).await);
            assert_eq!(
                before["mem"], "opened",
                "control: an agent without the guard lets its worker open its memory: {before}"
            );
        } else {
            println!("control skipped: Yama ptrace_scope is {yama}");
        }

        refuse_same_user_access().expect("the agent's guard");
        let after = success(run_here_or_in_worker(probe("after", true), &settings).await);
        assert_eq!(after["parent"], std::process::id(), "{after}");
        for way in ["mem", "environ", "fd", "ptrace"] {
            assert!(
                after[way]
                    .as_str()
                    .is_some_and(|s| s.starts_with("refused")),
                "the worker got in by {way}: {after}"
            );
        }
        assert_eq!(after["dumpable"], 0, "the worker is not dumpable: {after}");
        assert_eq!(
            after["marker_inherited"], false,
            "the agent's descriptor reached the worker: {after}"
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
    println!("{DONE}");
}

// ── CLOACINA-T-1255: a worker sets no_new_privs itself ───────────────

/// A worker sets `no_new_privs` before its first job, so a task cannot
/// get privileges through a setuid binary. This is true also where
/// nothing outside sets it (Docker, an agent started by hand). The
/// control: this test process, which plays the agent, does not have it.
/// Where it does (a container that sets it), the test cannot tell and
/// says so.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_worker_sets_no_new_privs_before_its_first_job() {
    if no_new_privs_of_self().as_deref() != Some("0") {
        println!(
            "skipped: the test process already has NoNewPrivs {:?}",
            no_new_privs_of_self()
        );
        return;
    }
    let settings = test_settings("no-new-privs", fast_watchdog(AgentMemory::Unknown));
    let got = success(
        run_here_or_in_worker(job("no-new-privs", TestAction::NoNewPrivs), &settings).await,
    );
    assert_eq!(got["no_new_privs"], "1", "{got}");
    assert_eq!(
        no_new_privs_of_self().as_deref(),
        Some("0"),
        "the agent process is not changed"
    );
}

// ── Memory: the task over its limit fails alone ───────────────────────

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_task_over_its_memory_limit_fails_alone() {
    let settings = test_settings("memory", fast_watchdog(AgentMemory::Unknown));
    let mut greedy = job(
        "greedy",
        TestAction::Allocate {
            bytes: 600 << 20,
            hold_ms: 20_000,
        },
    );
    greedy.packet.memory_bytes = Some(200 << 20);
    let mut modest = job(
        "modest",
        TestAction::Allocate {
            bytes: 8 << 20,
            hold_ms: 1_500,
        },
    );
    modest.packet.memory_bytes = Some(200 << 20);

    let started = std::time::Instant::now();
    let (greedy_end, modest_end) = tokio::join!(
        run_here_or_in_worker(greedy, &settings),
        run_here_or_in_worker(modest, &settings)
    );
    let (class, message) = failure(greedy_end);
    assert_eq!(class, FailureClassification::TaskError);
    assert!(
        message.contains("exceeded its memory limit of 200Mi"),
        "{message}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the task was stopped, it did not run out its 20 s"
    );
    success(modest_end);
}

/// A task with no request gets its share of the agent as its limit.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_task_with_no_request_is_held_to_its_share_of_the_agent() {
    let mut settings = test_settings("share", fast_watchdog(AgentMemory::Unknown));
    // An agent that offers 800Mi over 4 slots: 200Mi a task.
    settings.default_memory_limit = default_memory_share(Some(800 << 20), 4);
    assert_eq!(settings.default_memory_limit, Some(200 << 20));
    let greedy = job(
        "share",
        TestAction::Allocate {
            bytes: 600 << 20,
            hold_ms: 20_000,
        },
    );
    let (_, message) = failure(run_here_or_in_worker(greedy, &settings).await);
    assert!(
        message.contains("exceeded its memory limit of 200Mi"),
        "{message}"
    );
}

/// CLOACINA-T-1505: the agent stops a task for memory before its worker
/// writes `Started`. The worker was loading the package, and the message
/// says so.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_memory_stop_before_the_start_says_it_came_while_loading() {
    let settings = test_settings("memory-load", fast_watchdog(AgentMemory::Unknown));
    let mut greedy = job(
        "load-greedy",
        TestAction::Load {
            bytes: 600 << 20,
            hold_ms: 20_000,
        },
    );
    greedy.packet.memory_bytes = Some(200 << 20);
    let (class, message) = failure(run_here_or_in_worker(greedy, &settings).await);
    assert_eq!(class, FailureClassification::TaskError);
    assert!(
        message.contains("exceeded its memory limit of 200Mi while loading the package"),
        "{message}"
    );
}

/// The agent as a whole is out of memory. The agent stops its largest
/// worker with the other error, and continues.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn when_the_agent_is_out_of_memory_its_largest_worker_is_stopped() {
    // The agent's memory: what this process uses now and 150Mi more.
    let total = crate::memory::own_memory().unwrap() + (150 << 20);
    let settings = test_settings("agent-oom", fast_watchdog(AgentMemory::Sum { total }));
    let large = job(
        "large",
        TestAction::Allocate {
            bytes: 600 << 20,
            hold_ms: 20_000,
        },
    );
    let (class, message) = failure(run_here_or_in_worker(large, &settings).await);
    assert_eq!(class, FailureClassification::Transient);
    assert!(message.contains("the agent ran out of memory"), "{message}");
    assert!(!message.contains("exceeded its memory limit"), "{message}");
    // The agent takes the next task.
    let next = job("after-oom", TestAction::Report { secret: None });
    success(run_here_or_in_worker(next, &settings).await);
}

// ── Time limit: the worker is killed, with what it started ────────────

#[cfg(unix)]
#[tokio::test]
async fn a_task_past_its_time_limit_is_killed_before_its_slot_is_free() {
    let settings = test_settings("time", fast_watchdog(AgentMemory::Unknown));
    let pid_file = settings.work_root.join("child.pid");
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let mut slow = job(
        "slow",
        TestAction::StartChild {
            pid_file: pid_file.clone(),
            ms: 60_000,
        },
    );
    slow.packet.timeout_seconds = 1;

    let started = std::time::Instant::now();
    let run = tokio::spawn(async move {
        let end = run_here_or_in_worker(slow, &settings).await;
        (end, settings)
    });
    let grandchild = read_pid(&pid_file).await;
    assert!(is_alive(grandchild), "the task's own child runs");
    let (end, _settings) = run.await.unwrap();
    // `run_here_or_in_worker` is what holds the slot: at its return the
    // worker has exited, and what the task started is gone too.
    let (class, message) = failure(end);
    assert_eq!(class, FailureClassification::Timeout);
    assert_eq!(message, "task exceeded timeout of 1s");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "killed, not waited out"
    );
    let gone = (0..200).any(|_| {
        let alive = is_alive(grandchild);
        if alive {
            std::thread::sleep(Duration::from_millis(25));
        }
        !alive
    });
    assert!(gone, "the task's child {grandchild} outlived the kill");
}

/// CLOACINA-T-1554: the agent stops a task whose worker has not written
/// `Started` by its time limit and the load allowance. The message says
/// that the task did not start.
#[cfg(unix)]
#[tokio::test]
async fn a_task_that_does_not_start_in_time_says_so() {
    let settings = test_settings("no-start", fast_watchdog(AgentMemory::Unknown));
    let mut stuck = job(
        "stuck",
        TestAction::Load {
            bytes: 0,
            hold_ms: 60_000,
        },
    );
    stuck.packet.timeout_seconds = 1;
    let (class, message) = failure(run_here_or_in_worker(stuck, &settings).await);
    assert_eq!(class, FailureClassification::Timeout);
    assert_eq!(
        message,
        format!(
            "task did not start within {}s (its time limit of 1s and {}s to load the package)",
            1 + LOAD_ALLOWANCE.as_secs(),
            LOAD_ALLOWANCE.as_secs()
        )
    );
}

// ── Cancel ────────────────────────────────────────────────────────────

#[cfg(unix)]
#[tokio::test]
async fn a_cancel_stops_the_worker_and_nothing_is_reported() {
    let settings = test_settings("cancel", fast_watchdog(AgentMemory::Unknown));
    let pid_file = settings.work_root.join("child.pid");
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let long = job(
        "cancel",
        TestAction::StartChild {
            pid_file: pid_file.clone(),
            ms: 60_000,
        },
    );
    let started = std::time::Instant::now();
    let run = tokio::spawn(async move { run_here_or_in_worker(long, &settings).await });
    let grandchild = read_pid(&pid_file).await;

    assert!(
        dispatch_registry().cancel("dispatch-cancel"),
        "a worker was told to stop"
    );
    let end = run.await.unwrap();
    assert!(matches!(end, PacketEnd::Cancelled), "{end:?}");
    assert!(started.elapsed() < Duration::from_secs(20));
    let gone = (0..200).any(|_| {
        let alive = is_alive(grandchild);
        if alive {
            std::thread::sleep(Duration::from_millis(25));
        }
        !alive
    });
    assert!(gone, "the task's child {grandchild} outlived the cancel");
}

/// The agent does not start a packet that arrives after its cancel.
#[cfg(unix)]
#[tokio::test]
async fn a_dispatch_cancelled_before_it_arrives_is_not_started() {
    let settings = test_settings("early-cancel", fast_watchdog(AgentMemory::Unknown));
    assert!(
        !dispatch_registry().cancel("dispatch-early-cancel"),
        "no worker runs it yet"
    );
    let late = job("early-cancel", TestAction::Report { secret: None });
    let end = run_here_or_in_worker(late, &settings).await;
    assert!(matches!(end, PacketEnd::Cancelled), "{end:?}");
}

#[test]
fn the_registry_forgets_the_oldest_cancelled_dispatches() {
    let mut registry = DispatchRegistry::default();
    for n in 0..=CANCELLED_MEMORY {
        registry.cancel(&format!("d{n}"));
    }
    assert!(!registry.is_cancelled("d0"));
    assert!(registry.is_cancelled("d1"));
    assert!(registry.begin("d1").is_none());
    // A dispatch in work is told one time.
    let rx = registry.begin("live").expect("not cancelled");
    assert!(registry.cancel("live"));
    assert!(!registry.cancel("live"));
    drop(rx);
}

// ── Warm workers (CLOACINA-T-1126) ────────────────────────────────────

fn warm_config() -> WarmConfig {
    WarmConfig {
        max_idle: 4,
        idle_timeout: Duration::from_secs(60),
        max_jobs: 100,
        max_memory_percent: 50,
    }
}

/// Settings with warm workers on.
fn warm_settings(name: &str, config: WarmConfig) -> WorkerSettings {
    WorkerSettings {
        warm: WarmPool::new(config),
        ..test_settings(name, fast_watchdog(AgentMemory::Unknown))
    }
}

fn pid_of(end: PacketEnd) -> u64 {
    success(end)["pid"].as_u64().expect("a pid")
}

fn counts(settings: &WorkerSettings) -> cloacina_fleet_protocol::AgentWorkerCounts {
    let counts = settings.warm.take_counts().unwrap_or_default();
    settings.warm.restore_counts(&counts);
    counts
}

/// The second job of one package version reuses the worker, which has
/// the package loaded, and is faster.
#[cfg(unix)]
#[tokio::test]
async fn a_second_job_of_the_same_package_reuses_the_warm_worker_and_is_faster() {
    let settings = warm_settings("warm-reuse", warm_config());
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let (package, task) = python_package(&settings.work_root);

    let at = std::time::Instant::now();
    let first = run_here_or_in_worker(python_job("warm-1", &package, &task), &settings).await;
    let cold = at.elapsed();
    let at = std::time::Instant::now();
    let second = run_here_or_in_worker(python_job("warm-2", &package, &task), &settings).await;
    let warm = at.elapsed();
    println!("python task: cold worker {cold:?}, warm worker {warm:?}");

    let (first, second) = (pid_of(first), pid_of(second));
    assert_ne!(first, u64::from(std::process::id()), "a worker ran it");
    assert_eq!(first, second, "the second job ran in the same worker");
    assert!(
        warm < cold,
        "warm {warm:?} is not faster than cold {cold:?}"
    );
    let counts = counts(&settings);
    assert_eq!((counts.cold_starts, counts.warm_starts), (1, 1));
    assert_eq!(settings.warm.idle_len(), 1);
}

/// Another package, version, tenant, memory limit or kind of job never
/// takes the warm worker.
#[cfg(unix)]
#[tokio::test]
async fn a_job_of_another_package_version_or_tenant_never_takes_the_warm_worker() {
    // Room for every key below, so that none is pushed out.
    let settings = warm_settings(
        "warm-keys",
        WarmConfig {
            max_idle: 8,
            ..warm_config()
        },
    );
    let report = || TestAction::Report { secret: None };
    let base = pid_of(run_here_or_in_worker(job("k-base", report()), &settings).await);

    let mut other_version = job("k-version", report());
    other_version.package.digest = "another-digest".into();
    let mut other_tenant = job("k-tenant", report());
    other_tenant.packet.tenant_id = Some("acme".into());
    let mut other_tenant_ns = job("k-tenant-ns", report());
    other_tenant_ns.packet.task_name = "acme::pkg::wf::k".into();
    let mut other_limit = job("k-limit", report());
    other_limit.packet.memory_bytes = Some(300 << 20);
    for (what, one) in [
        ("version", other_version),
        ("tenant", other_tenant),
        ("namespace tenant", other_tenant_ns),
        ("memory limit", other_limit),
    ] {
        let pid = pid_of(run_here_or_in_worker(one, &settings).await);
        assert_ne!(pid, base, "a job of another {what} took the warm worker");
    }
    let again = pid_of(run_here_or_in_worker(job("k-again", report()), &settings).await);
    assert_eq!(again, base, "a job of the same key takes it");
}

/// The agent kills a job over its memory limit with its worker. The next
/// job of the key gets a new worker.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_job_over_its_memory_limit_ends_the_warm_worker() {
    let settings = warm_settings("warm-memory", warm_config());
    let limited = |name: &str, action: TestAction| {
        let mut one = job(name, action);
        one.packet.memory_bytes = Some(200 << 20);
        one
    };
    let first = pid_of(
        run_here_or_in_worker(
            limited("m-1", TestAction::Report { secret: None }),
            &settings,
        )
        .await,
    );
    let (class, message) = failure(
        run_here_or_in_worker(
            limited(
                "m-2",
                TestAction::Allocate {
                    bytes: 600 << 20,
                    hold_ms: 20_000,
                },
            ),
            &settings,
        )
        .await,
    );
    assert_eq!(class, FailureClassification::TaskError);
    assert!(
        message.contains("exceeded its memory limit of 200Mi"),
        "{message}"
    );
    assert_eq!(counts(&settings).warm_starts, 1, "the warm worker took it");
    assert!(
        !is_alive(first as u32),
        "the warm worker was killed with it"
    );
    let next = pid_of(
        run_here_or_in_worker(
            limited("m-3", TestAction::Report { secret: None }),
            &settings,
        )
        .await,
    );
    assert_ne!(next, first, "the next job got a fresh worker");
}

/// A time-limit kill and a cancel end the warm worker.
#[cfg(unix)]
#[tokio::test]
async fn a_time_limit_kill_and_a_cancel_end_the_warm_worker() {
    let settings = Arc::new(warm_settings("warm-kill", warm_config()));
    let report = || TestAction::Report { secret: None };
    let first = pid_of(run_here_or_in_worker(job("t-1", report()), &settings).await);
    let mut slow = job("t-2", TestAction::Block { ms: 60_000 });
    slow.packet.timeout_seconds = 1;
    let (class, _) = failure(run_here_or_in_worker(slow, &settings).await);
    assert_eq!(class, FailureClassification::Timeout);
    assert!(
        !is_alive(first as u32),
        "the time limit ended the warm worker"
    );

    let second = pid_of(run_here_or_in_worker(job("t-3", report()), &settings).await);
    assert_ne!(second, first);
    let long = job("t-4", TestAction::Block { ms: 60_000 });
    let run = {
        let settings = settings.clone();
        tokio::spawn(async move { run_here_or_in_worker(long, &settings).await })
    };
    // The cancel is for a job that runs: wait until it is registered.
    let mut told = false;
    for _ in 0..200 {
        if dispatch_registry().running.contains_key("dispatch-t-4") {
            told = dispatch_registry().cancel("dispatch-t-4");
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(told, "the cancel reached the job");
    assert!(matches!(run.await.unwrap(), PacketEnd::Cancelled));
    assert!(!is_alive(second as u32), "the cancel ended the warm worker");
    let third = pid_of(run_here_or_in_worker(job("t-5", report()), &settings).await);
    assert_ne!(third, second);
    assert_eq!(counts(&settings).warm_starts, 2);
}

/// The next job does not see what a job writes to its temporary
/// directory or sets in its environment. A job that leaves a process that
/// runs retires its worker.
#[cfg(unix)]
#[tokio::test]
async fn the_next_job_does_not_see_the_temp_files_environment_or_processes_of_the_last() {
    let settings = warm_settings("warm-clean", warm_config());
    let report = || TestAction::Report { secret: None };
    let first = pid_of(
        run_here_or_in_worker(
            job(
                "c-1",
                TestAction::WriteTemp {
                    file: "left-over.txt".into(),
                },
            ),
            &settings,
        )
        .await,
    );
    let seen = success(run_here_or_in_worker(job("c-2", report()), &settings).await);
    assert_eq!(seen["pid"].as_u64(), Some(first), "the same worker");
    assert_eq!(seen["tmp_files"], serde_json::json!([]), "{seen}");

    let set = pid_of(
        run_here_or_in_worker(
            job(
                "c-3",
                TestAction::SetEnv {
                    name: "T1126_LEFT_BY_A_JOB".into(),
                    value: "yes".into(),
                },
            ),
            &settings,
        )
        .await,
    );
    assert_eq!(set, first, "the same worker ran it");
    let after = success(run_here_or_in_worker(job("c-4", report()), &settings).await);
    assert_ne!(after["pid"].as_u64(), Some(first), "the worker was retired");
    assert!(
        !after["env"].to_string().contains("T1126_LEFT_BY_A_JOB"),
        "{after}"
    );

    let child_pid = settings.work_root.join("child.pid");
    let left = pid_of(
        run_here_or_in_worker(
            job(
                "c-5",
                TestAction::StartChild {
                    pid_file: child_pid.clone(),
                    ms: 0,
                },
            ),
            &settings,
        )
        .await,
    );
    let next = pid_of(run_here_or_in_worker(job("c-6", report()), &settings).await);
    assert_ne!(next, left, "a job that left a process retired its worker");
    let grandchild = read_pid(&child_pid).await;
    let gone = (0..200).any(|_| {
        let alive = is_alive(grandchild);
        if alive {
            std::thread::sleep(Duration::from_millis(25));
        }
        !alive
    });
    assert!(gone, "the process the job left was killed with its worker");
    assert_eq!(counts(&settings).retired.get("dirty"), Some(&2));
}

/// The agent retires a warm worker after its idle time, and after its job
/// cap.
#[cfg(unix)]
#[tokio::test]
async fn a_warm_worker_is_retired_after_its_idle_time_and_its_job_cap() {
    let settings = warm_settings(
        "warm-retire",
        WarmConfig {
            idle_timeout: Duration::from_millis(300),
            max_jobs: 2,
            ..warm_config()
        },
    );
    let report = || TestAction::Report { secret: None };
    let first = pid_of(run_here_or_in_worker(job("r-1", report()), &settings).await);
    assert_eq!(settings.warm.idle_len(), 1);
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(settings.warm.idle_len(), 0, "retired when idle");
    assert!(!is_alive(first as u32), "the idle worker has ended");

    let second = pid_of(run_here_or_in_worker(job("r-2", report()), &settings).await);
    assert_ne!(second, first);
    let third = pid_of(run_here_or_in_worker(job("r-3", report()), &settings).await);
    assert_eq!(third, second, "its second job");
    // CLOACINA-T-1159: at its cap the worker is replaced by one that
    // loaded in the background; then the old one is retired.
    let replaced = wait_for(|| {
        let idle = settings.warm.idle_memory();
        idle.len() == 1 && idle[0].0 as u64 != third && !is_alive(third as u32)
    })
    .await;
    assert!(replaced, "replaced and retired at its job cap");
    let fourth = pid_of(run_here_or_in_worker(job("r-4", report()), &settings).await);
    assert_ne!(fourth, third);
    let counts = counts(&settings);
    assert_eq!(counts.retired.get("idle"), Some(&1));
    assert_eq!(counts.retired.get("max_jobs"), Some(&1));
    assert_eq!(
        (counts.cold_starts, counts.warm_starts),
        (2, 2),
        "the job after the cap ran on the loaded replacement"
    );
}

/// CLOACINA-T-1291: a pool can set the idle time of its warm workers
/// (`CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS`). With a pool idle time of
/// 600 s, the agent keeps a worker idle for 61 s. With the default 60 s,
/// it retires the worker.
#[cfg(unix)]
#[tokio::test]
async fn a_pool_idle_time_keeps_a_warm_worker_past_the_default() {
    let report = || TestAction::Report { secret: None };
    let past_default = Duration::from_secs(DEFAULT_WARM_IDLE_SECONDS + 1);

    let pool_says = warm_settings(
        "warm-pool-idle",
        WarmConfig {
            idle_timeout: Duration::from_secs(600),
            ..warm_config()
        },
    );
    let first = pid_of(run_here_or_in_worker(job("p-1", report()), &pool_says).await);
    pool_says.warm.age_idle(past_default);
    let second = pid_of(run_here_or_in_worker(job("p-2", report()), &pool_says).await);
    assert_eq!(second, first, "kept past 60 s idle: the pool says 600 s");
    assert_eq!(counts(&pool_says).retired.get("idle"), None);

    let default = warm_settings(
        "warm-default-idle",
        WarmConfig {
            idle_timeout: Duration::from_secs(DEFAULT_WARM_IDLE_SECONDS),
            ..warm_config()
        },
    );
    let first = pid_of(run_here_or_in_worker(job("d-1", report()), &default).await);
    default.warm.age_idle(past_default);
    let second = pid_of(run_here_or_in_worker(job("d-2", report()), &default).await);
    assert_ne!(second, first, "retired after the default 60 s idle");
    assert_eq!(counts(&default).retired.get("idle"), Some(&1));
    let gone = wait_for(|| !is_alive(first as u32)).await;
    assert!(gone, "the idle worker has ended");
}

/// Wait up to 10 s for `done`.
#[cfg(unix)]
async fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..400 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

/// CLOACINA-T-1159: a series of jobs over the job cap pays no cold start
/// after the first. The old worker takes jobs until its replacement has
/// loaded, then the replacement takes them. Each old worker ends.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_at_its_job_cap_is_replaced_without_a_cold_start() {
    let settings = warm_settings(
        "warm-cap",
        WarmConfig {
            max_jobs: 3,
            ..warm_config()
        },
    );
    let report = || TestAction::Report { secret: None };
    let mut pids = Vec::new();
    for n in 0..40 {
        pids.push(pid_of(
            run_here_or_in_worker(job(&format!("cap-{n}"), report()), &settings).await,
        ));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut seen: Vec<u64> = Vec::new();
    for pid in &pids {
        if seen.last() != Some(pid) {
            assert!(!seen.contains(pid), "a retired worker came back: {pids:?}");
            seen.push(*pid);
        }
    }
    assert!(seen.len() >= 2, "the worker was replaced: {pids:?}");
    let counts = counts(&settings);
    assert_eq!(
        counts.cold_starts, 1,
        "no cold start after the first: {pids:?}"
    );
    assert_eq!(counts.warm_starts, 39);
    let last = *seen.last().unwrap();
    let ended = wait_for(|| {
        seen.iter()
            .filter(|p| **p != last)
            .all(|p| !is_alive(*p as u32))
    })
    .await;
    assert!(ended, "every replaced worker ended");
}

/// CLOACINA-T-1159: the load-only job of a replacement carries no
/// secrets and no data of the job it follows.
#[test]
fn the_load_only_job_has_no_secrets_and_no_job_data() {
    const VALUE: &str = "s3cr3t-value-of-t-1159";
    let mut task = job("w-task", TestAction::Report { secret: None });
    task.secrets.insert(
        "warehouse".into(),
        [("password".to_string(), VALUE.to_string())].into(),
    );
    task.packet.context = serde_json::json!({ "input": VALUE });
    task.output_end = Some(format!("end-line-{VALUE}"));
    let input = WorkerInput::Task(task);
    let warm = input.warm_up().expect("a load-only job");
    // No capture of its output: it has no attempt (CLOACINA-T-1091).
    assert_eq!(warm.output_end(), None);
    let line = serde_json::to_string(&warm).unwrap();
    assert!(!line.contains(VALUE), "{line}");
    assert!(!line.contains("task-w-task") && !line.contains("dispatch-w-task"));
    assert!(line.contains("\"warm_up\":true"), "{line}");
    assert_eq!(
        warm.warm_key(Some(1)),
        input.warm_key(Some(1)),
        "the same key"
    );
    // An ordinary job line does not name the field.
    let plain = serde_json::to_string(&WorkerInput::Task(job("w-plain", TestAction::Crash)));
    assert!(!plain.unwrap().contains("warm_up"));
    // A poll has none: its worker is retired at the cap.
    assert!(
        WorkerInput::Poll(poll_job("w_poll", None))
            .warm_up()
            .is_none()
    );
}

/// CLOACINA-T-1159: the temp check keeps an empty directory as it is,
/// and empties or makes again anything else.
#[cfg(unix)]
#[tokio::test]
async fn the_temp_check_keeps_an_empty_directory_and_empties_anything_else() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root = tempdir("tmp-check");
    let tmp = root.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let ino = std::fs::metadata(&tmp).unwrap().ino();
    assert!(spawn::reset_tmp(&tmp).await);
    assert_eq!(
        std::fs::metadata(&tmp).unwrap().ino(),
        ino,
        "left as it was"
    );

    std::fs::create_dir_all(tmp.join("sub")).unwrap();
    std::fs::write(tmp.join("sub").join("left.txt"), "x").unwrap();
    assert!(!spawn::tmp_is_clean(&tmp));
    assert!(spawn::reset_tmp(&tmp).await);
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0, "emptied");

    // A link in its place, to a directory with a file in it.
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("kept.txt"), "x").unwrap();
    std::fs::remove_dir(&tmp).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &tmp).unwrap();
    assert!(!spawn::tmp_is_clean(&tmp));
    assert!(spawn::reset_tmp(&tmp).await);
    let meta = std::fs::symlink_metadata(&tmp).unwrap();
    assert!(meta.file_type().is_dir(), "a directory again, not a link");
    assert!(
        elsewhere.join("kept.txt").exists(),
        "the link's target is not touched"
    );

    // An empty directory its owner may not write to.
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(!spawn::tmp_is_clean(&tmp));
    assert!(spawn::reset_tmp(&tmp).await);
    assert!(spawn::tmp_is_clean(&tmp));
    let _ = std::fs::remove_dir_all(&root);
}

/// CLOACINA-T-1159: a job that wrote nothing to its temporary directory
/// leaves the same directory for the next one. A job that wrote there
/// leaves an empty one.
#[cfg(unix)]
#[tokio::test]
async fn a_job_that_wrote_nothing_keeps_its_temp_directory() {
    use std::os::unix::fs::MetadataExt;
    let settings = warm_settings("warm-tmp-kept", warm_config());
    let report = || TestAction::Report { secret: None };
    let first = success(run_here_or_in_worker(job("tk-1", report()), &settings).await);
    let tmp = PathBuf::from(first["tmpdir"].as_str().unwrap());
    let ino = std::fs::metadata(&tmp).unwrap().ino();
    let second = success(run_here_or_in_worker(job("tk-2", report()), &settings).await);
    assert_eq!(second["pid"], first["pid"], "the same worker");
    assert_eq!(
        std::fs::metadata(&tmp).unwrap().ino(),
        ino,
        "not made again"
    );
    let wrote = pid_of(
        run_here_or_in_worker(
            job(
                "tk-3",
                TestAction::WriteTemp {
                    file: "left.txt".into(),
                },
            ),
            &settings,
        )
        .await,
    );
    assert_eq!(Some(wrote), first["pid"].as_u64());
    let after = success(run_here_or_in_worker(job("tk-4", report()), &settings).await);
    assert_eq!(after["pid"], first["pid"]);
    assert_eq!(after["tmp_files"], serde_json::json!([]), "{after}");
}

/// The next job of the worker cannot read the secrets of a job.
#[cfg(unix)]
#[tokio::test]
async fn the_secrets_of_one_job_are_not_readable_by_the_next() {
    const VALUE: &str = "s3cr3t-value-of-t-1126";
    let settings = warm_settings("warm-secret", warm_config());
    let ask = || TestAction::Report {
        secret: Some(("warehouse".into(), VALUE.into())),
    };
    let mut with_secret = job("s-1", ask());
    with_secret.secrets.insert(
        "warehouse".into(),
        [("password".to_string(), VALUE.to_string())].into(),
    );
    let first = success(run_here_or_in_worker(with_secret, &settings).await);
    assert_eq!(first["secret_ok"], true, "the first job read its secret");
    let second = success(run_here_or_in_worker(job("s-2", ask()), &settings).await);
    assert_eq!(second["pid"], first["pid"], "the same worker");
    assert_eq!(second["secret_ok"], false, "the next job cannot read it");
    assert!(!second.to_string().contains(VALUE), "{second}");
}

/// CLOACINA-T-1518: the agent reads a workflow secret from its files.
/// The value goes to the worker over stdin with the other secrets. The
/// task reads it; the worker's environment and arguments do not hold it.
#[cfg(unix)]
#[tokio::test]
async fn a_workflow_secret_is_read_from_its_files_and_sent_on_stdin() {
    const CANARY: &str = "canary-of-t-1518-in-a-file";
    let root = tempdir("wfs-root");
    let dir = root.join("orders-db");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("password"), CANARY).unwrap();

    let settings = test_settings("wfs-stdin", fast_watchdog(AgentMemory::Unknown));
    let mut task = job(
        "wfs-1",
        TestAction::Report {
            secret: Some(("orders-db".into(), CANARY.into())),
        },
    );
    crate::jobs::work::add_workflow_secrets(
        &["orders-db".to_string()],
        &root,
        "acme::orders_etl::wf::load",
        &mut task.secrets,
    )
    .unwrap();
    let out = success(run_here_or_in_worker(task, &settings).await);
    assert_ne!(out["pid"].as_u64(), Some(u64::from(std::process::id())));
    assert_eq!(out["secret_ok"], true, "the task read the secret");
    assert!(!out["env"].to_string().contains(CANARY), "{out}");
    assert!(!out["args"].to_string().contains(CANARY), "{out}");
}

/// CLOACINA-T-1518: a workflow secret with no files fails the task with
/// its name and path, and adds no secret.
#[test]
fn a_workflow_secret_that_is_not_mounted_fails_with_its_name_and_path() {
    let root = tempdir("wfs-missing");
    let mut secrets = HashMap::new();
    let err = crate::jobs::work::add_workflow_secrets(
        &["orders-db".to_string()],
        &root,
        "acme::orders_etl::wf::load",
        &mut secrets,
    )
    .unwrap_err();
    assert!(err.contains("orders-db"), "{err}");
    assert!(
        err.contains(&root.join("orders-db").display().to_string()),
        "{err}"
    );
    assert!(secrets.is_empty());
}

/// The agent retires a worker that holds more than its share of the
/// limit after a job.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_worker_that_grew_past_its_share_of_the_limit_is_retired() {
    let settings = warm_settings(
        "warm-grew",
        WarmConfig {
            max_memory_percent: 1,
            ..warm_config()
        },
    );
    let mut grow = job("g-1", TestAction::Report { secret: None });
    // Over 1% of 100Mi after any job. On Linux only anonymous and shared
    // memory counts, which stays under 10Mi for the test binary.
    grow.packet.memory_bytes = Some(100 << 20);
    let first = pid_of(run_here_or_in_worker(grow, &settings).await);
    assert_eq!(settings.warm.idle_len(), 0, "retired for its memory");
    assert!(!is_alive(first as u32));
    assert_eq!(counts(&settings).retired.get("memory"), Some(&1));
}

/// With warm workers off, each job gets a worker of its own.
#[cfg(unix)]
#[tokio::test]
async fn with_warm_workers_off_each_job_gets_a_new_worker() {
    let settings = test_settings("warm-off", fast_watchdog(AgentMemory::Unknown));
    let report = || TestAction::Report { secret: None };
    let first = pid_of(run_here_or_in_worker(job("o-1", report()), &settings).await);
    let second = pid_of(run_here_or_in_worker(job("o-2", report()), &settings).await);
    assert_ne!(first, second);
    assert!(!is_alive(first as u32));
    assert_eq!(counts(&settings).cold_starts, 2);
}

// ── Polls (CLOACINA-T-1143) ───────────────────────────────────────────

/// A poll that does `action` in place of a packaged trigger.
pub(crate) fn poll_job(name: &str, action: Option<TestAction>) -> PollJob {
    PollJob {
        packet: PollWorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            poll_id: format!("poll-{name}"),
            trigger_name: format!("{name}_poll"),
            workflow_name: "wf".into(),
            package_name: "pkg".into(),
            artifact: ArtifactRef {
                digest: "none".into(),
                fetch_url: "/none".into(),
                build_target_triple: cloacina_fleet_protocol::host_target_triple(),
            },
            timeout_seconds: 30,
            tenant_id: None,
            language: Some("rust".into()),
            not_after_unix_ms: None,
            cursor: None,
        },
        package: PreparedPackage {
            digest: "none".into(),
            library: None,
            source_archive: None,
            vendored_set: None,
            providers: Providers::None,
        },
        work_dir: PathBuf::new(),
        log_format: "text".into(),
        max_unpacked_bytes:
            cloacina::cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES,
        test_action: action,
    }
}

/// Pack a Python package with a workflow `t1143_py` and two poll
/// triggers: `t1143_fire` fires with the process id as `polled_by`, and
/// `t1143_skip` skips.
pub(crate) fn python_poll_package(dir: &std::path::Path) -> PreparedPackage {
    let source = dir.join("t1143-py");
    std::fs::create_dir_all(source.join("workflow/t1143_py")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        "[package]\nname = \"t1143-py\"\nversion = \"0.1.0\"\n\
         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
         extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"t1143_py\"\n\
         language = \"python\"\ndescription = \"worker test\"\n\
         entry_module = \"t1143_py.tasks\"\n",
    )
    .unwrap();
    std::fs::write(source.join("workflow/t1143_py/__init__.py"), "").unwrap();
    std::fs::write(
        source.join("workflow/t1143_py/tasks.py"),
        "import os\nimport cloaca\n\n\n@cloaca.task(dependencies=[])\n\
         def report(context):\n    return context\n\n\n\
         @cloaca.trigger(on=\"t1143_py\", poll_interval=\"5s\")\n\
         def t1143_fire():\n    \
         return cloaca.TriggerResult.fire(cloaca.Context({\"polled_by\": os.getpid()}))\n\n\n\
         @cloaca.trigger(on=\"t1143_py\", poll_interval=\"5s\")\n\
         def t1143_skip():\n    return cloaca.TriggerResult.skip()\n",
    )
    .unwrap();
    let archive = dir.join("t1143-py.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    PreparedPackage {
        digest: format!("t1143-py-{}", std::process::id()),
        library: None,
        source_archive: Some(archive),
        vendored_set: None,
        providers: Providers::None,
    }
}

/// A poll of `trigger` in the package of [`python_poll_package`].
fn python_poll_job(name: &str, package: &PreparedPackage, trigger: &str) -> PollJob {
    let mut one = poll_job(name, None);
    one.package = package.clone();
    one.packet.language = Some("python".into());
    one.packet.package_name = "t1143-py".into();
    one.packet.workflow_name = "t1143_py".into();
    one.packet.trigger_name = trigger.to_string();
    one
}

/// The answer as the server reads it from the report.
fn poll_answer(end: PacketEnd) -> cloacina::cloacina_workflow::TriggerResult {
    match end {
        PacketEnd::Report(outcome) => match cloacina::fleet::poll_result_from_outcome(outcome) {
            Ok(answer) => answer,
            Err(_) => panic!("not a poll answer"),
        },
        PacketEnd::Cancelled => panic!("the poll was cancelled"),
    }
}

/// Builds the fixture `examples/fixtures/task-logs-rust` one time in each
/// test process, and gives the path of its library. The build goes under
/// `CARGO_TARGET_DIR` when the test has one.
fn task_logs_library() -> &'static std::path::Path {
    static LIBRARY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    LIBRARY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/fixtures/task-logs-rust");
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(|d| PathBuf::from(d).join("fixture-task-logs-rust"))
            .unwrap_or_else(|| dir.join("target"));
        let status = std::process::Command::new(env!("CARGO"))
            .arg("build")
            .current_dir(&dir)
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .expect("start cargo build of the task-logs-rust fixture");
        assert!(status.success(), "the task-logs-rust fixture builds");
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let path = target
            .join("debug")
            .join(format!("libtask_logs_rust.{ext}"));
        assert!(path.exists(), "built library at {}", path.display());
        path
    })
}

/// Builds the fixture `examples/fixtures/async-tasks-rust` one time in
/// each test process, and gives the path of its library (CLOACINA-T-1310).
fn async_tasks_library() -> &'static std::path::Path {
    static LIBRARY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    LIBRARY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/fixtures/async-tasks-rust");
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(|d| PathBuf::from(d).join("fixture-async-tasks-rust"))
            .unwrap_or_else(|| dir.join("target"));
        let status = std::process::Command::new(env!("CARGO"))
            .arg("build")
            .current_dir(&dir)
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .expect("start cargo build of the async-tasks-rust fixture");
        assert!(status.success(), "the async-tasks-rust fixture builds");
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let path = target
            .join("debug")
            .join(format!("libasync_tasks_rust.{ext}"));
        assert!(path.exists(), "built library at {}", path.display());
        path
    })
}

/// A job that runs the task `local` of the async-tasks-rust fixture,
/// with `context`, under a time limit of `timeout_seconds`.
fn async_task_job(
    settings: &WorkerSettings,
    name: &str,
    local: &str,
    context: serde_json::Value,
    timeout_seconds: u32,
) -> WorkerJob {
    let library = settings.work_root.join(
        async_tasks_library()
            .file_name()
            .expect("the library has a file name"),
    );
    if !library.exists() {
        std::fs::create_dir_all(&settings.work_root).unwrap();
        std::fs::copy(async_tasks_library(), &library).unwrap();
    }
    let digest = format!("async-tasks-{}", std::process::id());
    let mut job = job(name, TestAction::Report { secret: None });
    job.test_action = None;
    job.packet.task_name = format!("public::async-tasks-rust::async_tasks_workflow::{local}");
    job.packet.context = context;
    job.packet.timeout_seconds = timeout_seconds;
    job.packet.artifact.digest = digest.clone();
    job.package.digest = digest;
    job.package.library = Some(library);
    job
}

/// CLOACINA-T-1505: a cold worker loads a package library from its file,
/// not from a copy of its bytes in memory. A library file larger than
/// the task's memory limit loads, and its task runs.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_library_file_larger_than_the_memory_limit_loads() {
    let settings = test_settings("large-library", fast_watchdog(AgentMemory::Unknown));
    let mut nap = async_task_job(
        &settings,
        "nap-large",
        "nap",
        serde_json::json!({ "ms": 10 }),
        60,
    );
    // The same library, with 384 MiB of zeros after it. The loader maps
    // the library's segments, not the bytes after them.
    let library = settings.work_root.join(format!(
        "large-{}",
        async_tasks_library()
            .file_name()
            .expect("the library has a file name")
            .to_string_lossy()
    ));
    std::fs::copy(async_tasks_library(), &library).unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&library)
        .unwrap();
    let size = file.metadata().unwrap().len();
    file.set_len(size + (384 << 20)).unwrap();
    nap.package.library = Some(library);
    nap.packet.artifact.digest = format!("large-{}", std::process::id());
    nap.package.digest = nap.packet.artifact.digest.clone();
    nap.packet.memory_bytes = Some(192 << 20);

    let out = success(run_here_or_in_worker(nap, &settings).await);
    assert_eq!(out["napped"], serde_json::json!(10));
}

/// CLOACINA-T-1310: a packaged task past its time limit fails with the
/// time-limit error. Its worker dropped the call and saw the task stop,
/// so it takes the next job of the package.
#[cfg(unix)]
#[tokio::test]
async fn a_packaged_task_past_its_time_limit_fails_and_its_worker_stays_warm() {
    let settings = warm_settings("warm-async-limit", warm_config());
    let slow = async_task_job(
        &settings,
        "nap-slow",
        "nap",
        serde_json::json!({ "ms": 60_000 }),
        1,
    );
    let (class, message) = failure(run_here_or_in_worker(slow, &settings).await);
    assert_eq!(class, FailureClassification::Timeout);
    assert_eq!(message, "task exceeded timeout of 1s");

    let quick = async_task_job(
        &settings,
        "nap-quick",
        "nap",
        serde_json::json!({ "ms": 10 }),
        60,
    );
    let out = success(run_here_or_in_worker(quick, &settings).await);
    assert_eq!(out["napped"], serde_json::json!(10));
    let counts = counts(&settings);
    assert_eq!(
        (counts.cold_starts, counts.warm_starts),
        (1, 1),
        "the second job ran in the warm worker: {counts:?}"
    );
}

/// CLOACINA-T-1310: the dropped call cannot stop a packaged task stuck in
/// code that does not await. The task fails at its time limit, and the
/// agent does not use its worker again (CLOACINA-A-0021).
#[cfg(unix)]
#[tokio::test]
async fn a_packaged_task_stuck_without_an_await_ends_its_worker() {
    let settings = warm_settings("warm-async-stuck", warm_config());
    let stuck = async_task_job(
        &settings,
        "block-long",
        "block",
        serde_json::json!({ "ms": 60_000 }),
        1,
    );
    let started = std::time::Instant::now();
    let (class, message) = failure(run_here_or_in_worker(stuck, &settings).await);
    assert_eq!(class, FailureClassification::Timeout);
    assert_eq!(message, "task exceeded timeout of 1s");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "stopped, not run out: {:?}",
        started.elapsed()
    );

    let quick = async_task_job(
        &settings,
        "nap-after",
        "nap",
        serde_json::json!({ "ms": 10 }),
        60,
    );
    success(run_here_or_in_worker(quick, &settings).await);
    let counts = counts(&settings);
    assert_eq!(
        (counts.cold_starts, counts.warm_starts),
        (2, 0),
        "the next job started a new worker: {counts:?}"
    );
}

/// CLOACINA-T-1158: the `tracing` line of a Rust poll trigger reaches the
/// host log when the poll runs in a worker process. The line is in the
/// span `poll`, with the poll's ids. The worker writes its stdout and
/// stderr to the output pipe that the agent reads. Here the test worker
/// writes them to a file, the host log.
#[cfg(unix)]
#[tokio::test]
async fn a_rust_poll_triggers_log_line_reaches_the_host_log_from_a_worker() {
    let mut settings = test_settings("poll-log", fast_watchdog(AgentMemory::Unknown));
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let host_log = settings.work_root.join("host.log");
    settings
        .env
        .push((CHILD_LOG_ENV.to_string(), host_log.display().to_string()));
    // A copy at its own path, as a build the agent fetched.
    let library = settings.work_root.join(
        task_logs_library()
            .file_name()
            .expect("the library has a file name"),
    );
    std::fs::copy(task_logs_library(), &library).unwrap();

    let mut one = poll_job("t1158", None);
    one.packet.poll_id = "p-1158".into();
    one.packet.trigger_name = "task_logs_poll".into();
    one.packet.package_name = "task-logs-rust".into();
    one.packet.workflow_name = "task_logs_workflow".into();
    one.packet.tenant_id = Some("acme".into());
    one.package.digest = format!("t1158-{}", std::process::id());
    one.package.library = Some(library);

    let answer = poll_answer(run_poll_in_worker(one, &settings).await);
    assert!(!answer.should_fire(), "the fixture skips");

    let log = std::fs::read_to_string(&host_log).unwrap_or_default();
    // CLOACINA-T-1168: the worker's stdout is a file, so its text logs
    // carry no ANSI colour codes.
    assert!(
        !log.contains('\u{1b}'),
        "the worker's text log has ANSI codes though its stdout is a file:\n{log:?}"
    );
    let line = log
        .lines()
        .find(|line| line.contains("packaged poll line"))
        .unwrap_or_else(|| panic!("the poll's tracing line is in the host log:\n{log}"))
        .to_string();
    println!("{line}");
    assert!(line.contains(" INFO "), "level kept: {line}");
    assert!(line.contains("task_logs::poll"), "target kept: {line}");
    assert!(
        line.contains(
            "poll{tenant=acme package=task-logs-rust trigger=task_logs_poll poll_id=p-1158}"
        ),
        "the poll's ids: {line}"
    );
}

/// A poll has no memory request, so the agent holds it to the share of
/// the agent. The poll over it fails alone, and a poll beside it
/// completes.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_poll_over_its_memory_limit_fails_alone() {
    let mut settings = test_settings("poll-memory", fast_watchdog(AgentMemory::Unknown));
    settings.default_memory_limit = Some(200 << 20);
    let greedy = poll_job(
        "poll_greedy",
        Some(TestAction::Allocate {
            bytes: 600 << 20,
            hold_ms: 20_000,
        }),
    );
    let modest = poll_job(
        "poll_modest",
        Some(TestAction::Allocate {
            bytes: 8 << 20,
            hold_ms: 1_500,
        }),
    );
    let started = std::time::Instant::now();
    let (greedy_end, modest_end) = tokio::join!(
        run_poll_in_worker(greedy, &settings),
        run_poll_in_worker(modest, &settings)
    );
    let (class, message) = failure(greedy_end);
    assert_eq!(class, FailureClassification::TaskError);
    assert!(
        message.contains("poll exceeded its memory limit of 200Mi"),
        "{message}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "stopped, not run out"
    );
    let modest = success(modest_end);
    assert_ne!(
        modest["pid"].as_u64().unwrap(),
        u64::from(std::process::id()),
        "the neighbour ran in a worker process"
    );
}

/// The agent kills a poll past its time limit, with what it started,
/// before its slot is free.
#[cfg(unix)]
#[tokio::test]
async fn a_poll_past_its_time_limit_is_killed_with_its_process_group() {
    let settings = test_settings("poll-time", fast_watchdog(AgentMemory::Unknown));
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let pid_file = settings.work_root.join("child.pid");
    let mut slow = poll_job(
        "poll_slow",
        Some(TestAction::StartChild {
            pid_file: pid_file.clone(),
            ms: 60_000,
        }),
    );
    slow.packet.timeout_seconds = 1;
    let started = std::time::Instant::now();
    let run = tokio::spawn(async move { run_poll_in_worker(slow, &settings).await });
    let grandchild = read_pid(&pid_file).await;
    let (class, message) = failure(run.await.unwrap());
    assert_eq!(class, FailureClassification::Timeout);
    assert_eq!(message, "poll exceeded timeout of 1s");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "killed, not waited out"
    );
    let gone = (0..200).any(|_| {
        let alive = is_alive(grandchild);
        if alive {
            std::thread::sleep(Duration::from_millis(25));
        }
        !alive
    });
    assert!(gone, "the poll's child {grandchild} outlived the kill");
}

/// A real Python poll trigger runs in a worker. The answers reach the
/// server as before: fire with the trigger's context, and skip. The
/// same poll in the agent process gives the same answer.
#[cfg(unix)]
#[tokio::test]
async fn a_python_poll_runs_in_a_worker_and_answers_as_before() {
    let settings = test_settings("py-poll", fast_watchdog(AgentMemory::Unknown));
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let package = python_poll_package(&settings.work_root);
    let here = std::process::id();

    let fired = poll_answer(
        run_poll_in_worker(
            python_poll_job("py_poll_fire", &package, "t1143_fire"),
            &settings,
        )
        .await,
    );
    let ctx = fired
        .into_context()
        .expect("fire with the trigger's context");
    let polled_by = ctx.get("polled_by").and_then(|v| v.as_u64()).unwrap();
    assert_ne!(polled_by, u64::from(here), "a worker process ran the poll");

    let skipped = poll_answer(
        run_poll_in_worker(
            python_poll_job("py_poll_skip", &package, "t1143_skip"),
            &settings,
        )
        .await,
    );
    assert!(!skipped.should_fire(), "skip");

    let missing = run_poll_in_worker(
        python_poll_job("py_poll_missing", &package, "t1143_none"),
        &settings,
    )
    .await;
    let (class, message) = failure(missing);
    assert_eq!(class, FailureClassification::Validation);
    assert!(
        message.contains("has no poll trigger 't1143_none'"),
        "{message}"
    );

    // In the agent process: the same answer, from this process.
    cloacina_python::install();
    let mut inline = python_poll_job("py_poll_inline", &package, "t1143_fire");
    inline.work_dir = settings.work_root.join("t1143-inline");
    let fired = crate::jobs::poll::run_poll_job(inline, Some(Duration::from_secs(30)), || {}).await;
    let ctx = cloacina::fleet::poll_result_from_outcome(fired)
        .ok()
        .and_then(|r| r.into_context())
        .expect("fire with the trigger's context");
    assert_eq!(
        ctx.get("polled_by").and_then(|v| v.as_u64()),
        Some(u64::from(here))
    );
}

/// CLOACINA-T-1645: a poll trigger in the module of a computation graph runs
/// in a worker, as one of a workflow module does.
#[cfg(unix)]
#[tokio::test]
async fn a_poll_trigger_of_a_python_graph_module_runs_in_a_worker() {
    let settings = test_settings("py-graph-poll", fast_watchdog(AgentMemory::Unknown));
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let source = settings.work_root.join("t1645-py");
    std::fs::create_dir_all(source.join("workflow/t1645_py")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        "[package]\nname = \"t1645-py\"\nversion = \"0.1.0\"\n\
         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
         extension = \"cloacina\"\n\n[metadata]\ngraph_name = \"t1645_graph\"\n\
         language = \"python\"\ndescription = \"worker test\"\n\
         entry_module = \"t1645_py.graph\"\n",
    )
    .unwrap();
    std::fs::write(source.join("workflow/t1645_py/__init__.py"), "").unwrap();
    std::fs::write(
        source.join("workflow/t1645_py/graph.py"),
        r#"import cloaca

@cloaca.passthrough_accumulator
def ticks(event):
    return event

@cloaca.reactor(name="t1645_reactor", accumulators=["ticks"])
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder(
    "t1645_graph", reactor=TickReactor, graph={"entry": {"inputs": ["ticks"]}}
):

    @cloaca.node
    def entry(ticks):
        return {"seen": True}

@cloaca.trigger(on="report", poll_interval="5s")
def t1645_fire():
    return cloaca.TriggerResult.fire(cloaca.Context({"from": "graph"}))
"#,
    )
    .unwrap();
    let archive = settings.work_root.join("t1645-py.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    let package = PreparedPackage {
        digest: format!("t1645-py-{}", std::process::id()),
        library: None,
        source_archive: Some(archive),
        vendored_set: None,
        providers: Providers::None,
    };
    let mut job = python_poll_job("py_graph_poll", &package, "t1645_fire");
    job.packet.package_name = "t1645-py".into();
    job.packet.workflow_name = "report".into();

    let fired = poll_answer(run_poll_in_worker(job, &settings).await);
    let ctx = fired
        .into_context()
        .expect("fire with the trigger's context");
    assert_eq!(ctx.get("from"), Some(&serde_json::json!("graph")));
}

/// A second poll of one build uses the warm worker again, under a key of
/// kind `poll`. A task of the same build does not take it, and a poll of
/// another tenant does not take it.
#[cfg(unix)]
#[tokio::test]
async fn a_second_poll_reuses_the_warm_worker_and_a_task_does_not() {
    let settings = warm_settings("warm-poll", warm_config());
    let report = || TestAction::Report { secret: None };
    let first = pid_of(run_poll_in_worker(poll_job("wp_1", Some(report())), &settings).await);
    let second = pid_of(run_poll_in_worker(poll_job("wp_2", Some(report())), &settings).await);
    assert_ne!(first, u64::from(std::process::id()), "a worker ran it");
    assert_eq!(first, second, "the second poll ran in the same worker");

    // A task of the same digest, tenant and language: another kind.
    let task = pid_of(run_here_or_in_worker(job("wp-task", report()), &settings).await);
    assert_ne!(task, first, "a task took a poll's warm worker");
    let mut other_tenant = poll_job("wp_tenant", Some(report()));
    other_tenant.packet.tenant_id = Some("acme".into());
    let tenant = pid_of(run_poll_in_worker(other_tenant, &settings).await);
    assert_ne!(
        tenant, first,
        "a poll of another tenant took the warm worker"
    );

    let again = pid_of(run_poll_in_worker(poll_job("wp_3", Some(report())), &settings).await);
    assert_eq!(again, first, "a poll of the same key takes it");
    let counts = counts(&settings);
    assert_eq!((counts.cold_starts, counts.warm_starts), (3, 2));
}

/// The cost of a poll in a worker, cold and warm, against the agent
/// process (CLOACINA-T-1143). Run it by hand: `cargo test -p cloacina-agent
/// -- --ignored --nocapture poll_cost`. A Rust poll runs when
/// `CLOACINA_AGENT_TEST_POLL_LIB` names a built library with a poll
/// trigger and `CLOACINA_AGENT_TEST_POLL_TRIGGER` its name.
#[cfg(unix)]
#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn poll_cost() {
    let rounds = 20;
    let cold = test_settings("poll-cost-cold", fast_watchdog(AgentMemory::Unknown));
    let warm = warm_settings("poll-cost-warm", warm_config());
    std::fs::create_dir_all(&cold.work_root).unwrap();
    std::fs::create_dir_all(&warm.work_root).unwrap();
    cloacina_python::install();

    type MakePoll = Box<dyn Fn(&str) -> PollJob>;
    let mut kinds: Vec<(&str, MakePoll)> = Vec::new();
    let package = python_poll_package(&cold.work_root);
    kinds.push((
        "python",
        Box::new(move |name| python_poll_job(name, &package, "t1143_fire")),
    ));
    if let (Some(lib), Ok(trigger)) = (
        std::env::var_os("CLOACINA_AGENT_TEST_POLL_LIB"),
        std::env::var("CLOACINA_AGENT_TEST_POLL_TRIGGER"),
    ) {
        let lib = PathBuf::from(lib);
        kinds.push((
            "rust",
            Box::new(move |name| {
                let mut one = poll_job(name, None);
                one.package.digest = format!("pc-rust-{}", std::process::id());
                one.package.library = Some(lib.clone());
                one.packet.trigger_name = trigger.clone();
                one
            }),
        ));
    }
    for (kind, make) in &kinds {
        measure(
            &format!("{kind} poll, a new worker each poll"),
            rounds,
            |n| run_poll_in_worker(make(&format!("pc-cold-{kind}-{n}")), &cold),
        )
        .await;
        measure(&format!("{kind} poll, warm worker"), rounds, |n| {
            run_poll_in_worker(make(&format!("pc-warm-{kind}-{n}")), &warm)
        })
        .await;
        if let Some((pid, used)) = warm.warm.idle_memory().pop() {
            println!(
                "IDLE {kind} poll: warm worker {pid} holds {}",
                used.map_or("?".to_string(), crate::memory::format_bytes)
            );
        }
        measure(&format!("{kind} poll, in the agent process"), rounds, |n| {
            let mut one = make(&format!("pc-inline-{kind}-{n}"));
            one.work_dir = cold.work_root.join(format!("pc-inline-{kind}"));
            async move {
                PacketEnd::Report(
                    crate::jobs::poll::run_poll_job(one, Some(Duration::from_secs(30)), || {})
                        .await,
                )
            }
        })
        .await;
    }
}

// ── A worker that dies fails its own task only ────────────────────────

#[cfg(unix)]
#[tokio::test]
async fn a_worker_that_crashes_fails_its_task_with_a_reason() {
    let settings = test_settings("crash", fast_watchdog(AgentMemory::Unknown));
    let (class, message) =
        failure(run_here_or_in_worker(job("crash", TestAction::Crash), &settings).await);
    assert_eq!(class, FailureClassification::TaskError);
    assert!(
        message.contains("worker process ended with no result"),
        "{message}"
    );
    success(
        run_here_or_in_worker(
            job("after-crash", TestAction::Report { secret: None }),
            &settings,
        )
        .await,
    );
}

// ── The output of a task (CLOACINA-T-1091) ────────────────────────────

fn print_job(name: &str, stdout: &str, stderr: &str, fail: bool, block_ms: u64) -> WorkerJob {
    job(
        name,
        TestAction::Print {
            stdout: stdout.into(),
            stderr: stderr.into(),
            c_stdout: String::new(),
            fail,
            block_ms,
        },
    )
}

fn taken_output(job: &WorkerJob) -> cloacina_fleet_protocol::AttemptOutput {
    let key = crate::output::output_key(
        &job.packet.task_execution_id,
        job.packet.attempt,
        job.packet.dispatch_id.as_deref(),
    );
    crate::output::take_output(&key).expect("the attempt's output is kept")
}

/// The stdout and stderr of a task that fails are one stream. The agent
/// masks the exact value of the task's own secret, and keeps the
/// attempt's output for its report.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_task_keeps_its_stdout_and_stderr_masked() {
    let settings = test_settings("output-fail", fast_watchdog(AgentMemory::Unknown));
    let mut one = print_job(
        "output-fail",
        "out line with hunter2\n",
        "err line\n",
        true,
        0,
    );
    one.secrets.insert(
        "db".into(),
        BTreeMap::from([("password".to_string(), "hunter2".to_string())]),
    );
    let key_job = print_job("output-fail", "", "", true, 0);
    let (class, _) = failure(run_here_or_in_worker(one, &settings).await);
    assert_eq!(class, FailureClassification::TaskError);
    let out = taken_output(&key_job);
    assert!(out.text.contains("out line with ***\n"), "{:?}", out.text);
    assert!(out.text.contains("err line\n"), "{:?}", out.text);
    assert!(!out.text.contains("hunter2"), "{:?}", out.text);
    assert!(!out.text.contains("cloacina-output-end"), "{:?}", out.text);
    assert!(!out.cut);
}

/// A success keeps its output, with the cap of the packet. The worker
/// flushes the C stdio buffers before the end line. With masking off, the
/// value stays.
#[cfg(unix)]
#[tokio::test]
async fn a_success_keeps_the_end_of_its_output_under_the_cap() {
    let mut settings = test_settings("output-cap", fast_watchdog(AgentMemory::Unknown));
    settings.mask_task_output = false;
    let mut one = job(
        "output-cap",
        TestAction::Print {
            stdout: format!("{}END-OF-RUST hunter2\n", "x".repeat(4096)),
            stderr: String::new(),
            c_stdout: "from C stdio\n".into(),
            fail: false,
            block_ms: 0,
        },
    );
    one.packet.output_max_bytes = Some(64);
    one.secrets.insert(
        "db".into(),
        BTreeMap::from([("password".to_string(), "hunter2".to_string())]),
    );
    let key_job = print_job("output-cap", "", "", false, 0);
    success(run_here_or_in_worker(one, &settings).await);
    let out = taken_output(&key_job);
    assert!(out.cut);
    assert!(out.text.len() <= 64, "{}", out.text.len());
    assert!(out.total_bytes > 4096, "{}", out.total_bytes);
    assert!(out.text.contains("from C stdio\n"), "{:?}", out.text);
    assert!(
        out.text.contains("hunter2"),
        "masking is off: {:?}",
        out.text
    );
}

/// A task that the agent killed at its time limit leaves what it wrote
/// before the kill. The agent sends it with the failure.
#[cfg(unix)]
#[tokio::test]
async fn a_task_killed_at_its_time_limit_keeps_its_output() {
    let settings = test_settings("output-time", fast_watchdog(AgentMemory::Unknown));
    let mut slow = print_job("output-time", "before the kill\n", "", false, 60_000);
    slow.packet.timeout_seconds = 1;
    let key_job = print_job("output-time", "", "", false, 0);
    let (class, _) = failure(run_here_or_in_worker(slow, &settings).await);
    assert_eq!(class, FailureClassification::Timeout);
    let out = taken_output(&key_job);
    assert!(out.text.contains("before the kill\n"), "{:?}", out.text);
}

/// An inline task runs in the agent process, so the agent keeps no
/// output.
#[tokio::test]
async fn an_inline_task_keeps_no_output() {
    let settings = test_settings("output-inline", fast_watchdog(AgentMemory::Unknown));
    let mut one = print_job("output-inline", "inline line\n", "", false, 0);
    one.packet.inline = true;
    let key_job = print_job("output-inline", "", "", false, 0);
    success(run_here_or_in_worker(one, &settings).await);
    let key = crate::output::output_key(
        &key_job.packet.task_execution_id,
        key_job.packet.attempt,
        key_job.packet.dispatch_id.as_deref(),
    );
    assert!(crate::output::take_output(&key).is_none());
}

// ── A worker does not outlive its agent ───────────────────────────────

/// The agent holds the worker's stdin open. When the agent stops, the
/// pipe closes, and the worker kills its own process group.
#[cfg(unix)]
#[test]
fn a_worker_ends_when_its_agent_is_gone() {
    use cloacina::packaging::build_child::{
        ChildPolicy, ChildRlimits, ChildStep, build_child_command,
    };
    use std::io::{BufRead, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    let settings = test_settings("orphan", fast_watchdog(AgentMemory::Unknown));
    let (result_read, result_write) = std::io::pipe().unwrap();
    let result_fd = result_write.as_raw_fd();
    let no_limits = ChildRlimits {
        cpu_s: u64::MAX,
        mem_bytes: u64::MAX,
        files: u64::MAX,
        procs: u64::MAX,
    };
    let mut policy = ChildPolicy::worker(no_limits)
        .capped_at_own_limits()
        .env(RESULT_FD_ENV, result_fd.to_string());
    for (key, value) in &settings.env {
        policy = policy.env(key, value);
    }
    let mut cmd = build_child_command(
        settings.program.to_str().unwrap(),
        &policy,
        ChildStep::Build,
    );
    cmd.args(&settings.args).stdin(std::process::Stdio::piped());
    // SAFETY: only `fcntl`, after fork and before exec.
    unsafe {
        cmd.pre_exec(move || {
            let flags = libc::fcntl(result_fd, libc::F_GETFD);
            libc::fcntl(result_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    drop(result_write);

    let mut stdin = child.stdin.take().unwrap();
    let mut line = serde_json::to_vec(&WorkerInput::Task(job(
        "orphan",
        TestAction::Block { ms: 60_000 },
    )))
    .unwrap();
    line.push(b'\n');
    stdin.write_all(&line).unwrap();
    stdin.flush().unwrap();

    // The task runs.
    let mut first = String::new();
    std::io::BufReader::new(result_read)
        .read_line(&mut first)
        .unwrap();
    assert!(first.contains("started"), "{first}");

    // The agent goes away: its end of the pipe closes.
    let gone_at = std::time::Instant::now();
    drop(stdin);
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{status}");
    assert!(
        gone_at.elapsed() < Duration::from_secs(10),
        "the worker ended at once, not after its 60 s"
    );
}

// ── The limits a worker starts with ───────────────────────────────────

#[cfg(unix)]
#[test]
fn the_address_space_ceiling_follows_the_memory_limit() {
    let limits = spawn::worker_rlimits(Some(1 << 30), 60, 8);
    assert_eq!(limits.mem_bytes, (8 << 30) + ADDRESS_SPACE_SLACK);
    assert_eq!(limits.files, WORKER_MAX_OPEN_FILES);
    assert_eq!(limits.procs, WORKER_MAX_PROCESSES);
    assert!(limits.cpu_s >= 60 + LOAD_ALLOWANCE.as_secs() + 60);
    // No limit, or the factor 0: no ceiling of the agent's own.
    assert_eq!(spawn::worker_rlimits(None, 60, 8).mem_bytes, u64::MAX);
    assert_eq!(
        spawn::worker_rlimits(Some(1 << 30), 60, 0).mem_bytes,
        u64::MAX
    );
}

#[test]
fn a_task_request_is_its_limit_and_no_request_gets_the_share() {
    let mut settings = WorkerSettings::unlimited(PathBuf::from("/nonexistent"));
    let mut asked = job("limit", TestAction::Crash).packet;
    assert_eq!(settings.memory_limit_for(asked.memory_bytes), None);
    settings.default_memory_limit = default_memory_share(Some(3 << 30), 4);
    assert_eq!(
        settings.memory_limit_for(asked.memory_bytes),
        Some(768 << 20)
    );
    asked.memory_bytes = Some(2 << 30);
    assert_eq!(settings.memory_limit_for(asked.memory_bytes), Some(2 << 30));
    assert_eq!(default_memory_share(None, 4), None);
    assert_eq!(default_memory_share(Some(1 << 30), 0), Some(1 << 30));
}

/// The start cost of a worker: process start, runtime start, one result.
/// Run it by hand: `cargo test -p cloacina-agent -- --ignored --nocapture
/// worker_start_cost`. With `CLOACINA_AGENT_BIN` set to a built agent
/// binary, it measures that binary. The job then ends as a refusal,
/// because it has no package.
#[cfg(unix)]
#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn worker_start_cost() {
    let mut settings = test_settings("cost", fast_watchdog(AgentMemory::Unknown));
    let real = std::env::var_os("CLOACINA_AGENT_BIN");
    if let Some(bin) = &real {
        settings.program = PathBuf::from(bin);
        settings.args = vec![WORKER_ARG.to_string()];
        settings.env.clear();
    }
    let rounds = 20;
    let mut times = Vec::new();
    for n in 0..rounds {
        let mut one = job(&format!("cost-{n}"), TestAction::Report { secret: None });
        if real.is_some() {
            one.package.library = Some(PathBuf::from("/nonexistent/library"));
        }
        let at = std::time::Instant::now();
        let end = run_here_or_in_worker(one, &settings).await;
        times.push(at.elapsed());
        assert!(matches!(end, PacketEnd::Report(_)), "{end:?}");
    }
    times.sort();
    println!(
        "worker start cost over {rounds} runs ({}): min {:?}, median {:?}, max {:?}",
        if real.is_some() {
            "agent binary"
        } else {
            "test binary"
        },
        times[0],
        times[rounds / 2],
        times[rounds - 1]
    );

    // A Python task: the same, and the interpreter start, the unpack of a
    // small package and the import of one module with no dependencies.
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let (package, task) = python_package(&settings.work_root);
    let mut python = Vec::new();
    for n in 0..rounds {
        let one = python_job(&format!("cost-py-{n}"), &package, &task);
        let at = std::time::Instant::now();
        let end = run_here_or_in_worker(one, &settings).await;
        python.push(at.elapsed());
        success(end);
    }
    python.sort();
    println!(
        "python task in a worker over {rounds} runs: min {:?}, median {:?}, max {:?}",
        python[0],
        python[rounds / 2],
        python[rounds - 1]
    );
}

/// Packs a Python package with one task, `report`. The task runs after an
/// import of a set of standard-library modules (`asyncio`, `decimal`,
/// `email`, `http.client`, `json`, `logging`, `sqlite3`, `xml.etree`,
/// ...). No fixture of the repository has a third-party data stack.
fn python_heavy_package(dir: &std::path::Path) -> (PreparedPackage, String) {
    let source = dir.join("t1126-heavy");
    std::fs::create_dir_all(source.join("workflow/t1126_heavy")).unwrap();
    std::fs::write(
        source.join("package.toml"),
        "[package]\nname = \"t1126-heavy\"\nversion = \"0.1.0\"\n\
         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
         extension = \"cloacina\"\n\n[metadata]\nworkflow_name = \"t1126_heavy\"\n\
         language = \"python\"\ndescription = \"worker test\"\n\
         entry_module = \"t1126_heavy.tasks\"\n",
    )
    .unwrap();
    std::fs::write(source.join("workflow/t1126_heavy/__init__.py"), "").unwrap();
    std::fs::write(
        source.join("workflow/t1126_heavy/tasks.py"),
        "import os\nimport asyncio, csv, dataclasses, datetime, decimal, email.mime.text\n\
         import fractions, http.client, json, logging.handlers, sqlite3, statistics\n\
         import urllib.request, uuid, xml.etree.ElementTree, zipfile\nimport cloaca\n\n\n\
         @cloaca.task(dependencies=[])\n\
         def report(context):\n    context.set(\"pid\", os.getpid())\n    return context\n",
    )
    .unwrap();
    let archive = dir.join("t1126-heavy.cloacina");
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    (
        PreparedPackage {
            digest: format!("t1126-heavy-{}", std::process::id()),
            library: None,
            source_archive: Some(archive),
            vendored_set: None,
            providers: Providers::None,
        },
        "public::t1126-heavy::t1126_heavy::report".to_string(),
    )
}

/// Run `one` `rounds` times and print the min, median and max.
async fn measure<F, Fut>(label: &str, rounds: usize, mut one: F) -> Duration
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = PacketEnd>,
{
    let mut times = Vec::new();
    for n in 0..rounds {
        let at = std::time::Instant::now();
        let end = one(n).await;
        times.push(at.elapsed());
        success(end);
    }
    times.sort();
    println!(
        "MEASURE {label} over {rounds} runs: min {:?}, median {:?}, max {:?}",
        times[0],
        times[rounds / 2],
        times[rounds - 1]
    );
    times[rounds / 2]
}

/// The cost of a job in a worker for each kind of package
/// (CLOACINA-T-1126, CLOACINA-T-1132). Run it by hand: `cargo test -p
/// cloacina-agent -- --ignored --nocapture job_cost_by_kind`, or by the
/// manual workflow `measure.yml`, which fills these variables from an
/// agent's cache:
///
/// - `CLOACINA_AGENT_BIN`: a built agent binary is the worker, as in
///   `worker_start_cost`. Without it the test binary is.
/// - `CLOACINA_AGENT_TEST_TASK_LIB` and `CLOACINA_AGENT_TEST_TASK`: a
///   built workflow library and the full name of one of its tasks.
/// - `CLOACINA_AGENT_TEST_CONSTRUCTOR_LIB`,
///   `CLOACINA_AGENT_TEST_CONSTRUCTOR_PROVIDERS` and
///   `CLOACINA_AGENT_TEST_CONSTRUCTOR_TASK`: a constructor node, its
///   library and its staged providers. It runs with a memory request of
///   `CLOACINA_AGENT_TEST_CONSTRUCTOR_MEMORY` bytes (default 1 GiB), so
///   under the address-space ceiling that follows from it.
/// - `CLOACINA_AGENT_TEST_DATASTACK_ARCHIVE`,
///   `CLOACINA_AGENT_TEST_DATASTACK_VENDOR` and
///   `CLOACINA_AGENT_TEST_DATASTACK_TASK`: a Python task with a data
///   stack, its source archive and the set the compiler vendored.
#[cfg(unix)]
#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn job_cost_by_kind() {
    // `CLOACINA_AGENT_TEST_WARM=1`: with warm workers (CLOACINA-T-1126).
    let warm = std::env::var_os("CLOACINA_AGENT_TEST_WARM").is_some();
    let mut settings = if warm {
        warm_settings("kind-cost", warm_config())
    } else {
        test_settings("kind-cost", fast_watchdog(AgentMemory::Unknown))
    };
    let real = std::env::var_os("CLOACINA_AGENT_BIN");
    if let Some(bin) = &real {
        settings.program = PathBuf::from(bin);
        settings.args = vec![WORKER_ARG.to_string()];
        settings.env.clear();
    }
    // On a line of its own: the test harness prints the test name first.
    println!(
        "\nWORKER {}, {}",
        if real.is_some() {
            "agent binary"
        } else {
            "test binary"
        },
        if warm { "warm" } else { "cold" }
    );
    let settings = settings;
    std::fs::create_dir_all(&settings.work_root).unwrap();
    let rounds = 20;
    // The worker used last is the last one in the pool.
    let idle_memory = |label: &str| {
        if let Some((pid, used)) = settings.warm.idle_memory().pop() {
            println!(
                "IDLE {label}: warm worker {pid} holds {}",
                used.map_or("?".to_string(), crate::memory::format_bytes)
            );
        }
    };

    if let (Some(lib), Ok(task)) = (
        std::env::var_os("CLOACINA_AGENT_TEST_TASK_LIB"),
        std::env::var("CLOACINA_AGENT_TEST_TASK"),
    ) {
        let lib = PathBuf::from(lib);
        measure("rust task in a worker", rounds, |n| {
            let mut one = job(&format!("kc-rust-{n}"), TestAction::Crash);
            one.test_action = None;
            one.packet.task_name = task.clone();
            one.package.digest = format!("kc-rust-{}", std::process::id());
            one.package.library = Some(lib.clone());
            run_here_or_in_worker(one, &settings)
        })
        .await;
        idle_memory("rust task");
    }

    if let (Some(lib), Some(providers), Ok(task)) = (
        std::env::var_os("CLOACINA_AGENT_TEST_CONSTRUCTOR_LIB"),
        std::env::var_os("CLOACINA_AGENT_TEST_CONSTRUCTOR_PROVIDERS"),
        std::env::var("CLOACINA_AGENT_TEST_CONSTRUCTOR_TASK"),
    ) {
        let lib = PathBuf::from(lib);
        let providers = PathBuf::from(providers);
        let limit: u64 = std::env::var("CLOACINA_AGENT_TEST_CONSTRUCTOR_MEMORY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1 << 30);
        let label = format!(
            "constructor node, {} limit, in a worker",
            crate::memory::format_bytes(limit)
        );
        measure(&label, rounds, |n| {
            let mut one = job(&format!("kc-ctor-{n}"), TestAction::Crash);
            one.test_action = None;
            one.packet.task_name = task.clone();
            one.packet.memory_bytes = Some(limit);
            one.package.digest = format!("kc-ctor-{}", std::process::id());
            one.package.library = Some(lib.clone());
            one.package.providers = Providers::Staged(providers.clone());
            run_here_or_in_worker(one, &settings)
        })
        .await;
        idle_memory("constructor node");
    }

    if let (Some(archive), Ok(task)) = (
        std::env::var_os("CLOACINA_AGENT_TEST_DATASTACK_ARCHIVE"),
        std::env::var("CLOACINA_AGENT_TEST_DATASTACK_TASK"),
    ) {
        let package = PreparedPackage {
            digest: format!("kc-data-{}", std::process::id()),
            library: None,
            source_archive: Some(PathBuf::from(archive)),
            vendored_set: std::env::var_os("CLOACINA_AGENT_TEST_DATASTACK_VENDOR")
                .map(PathBuf::from),
            providers: Providers::None,
        };
        measure(
            "python task (pandas, pyarrow, duckdb) in a worker",
            rounds,
            |n| {
                run_here_or_in_worker(
                    python_job(&format!("kc-data-{n}"), &package, &task),
                    &settings,
                )
            },
        )
        .await;
        idle_memory("python task (pandas, pyarrow, duckdb)");
    }

    let (small, small_task) = python_package(&settings.work_root);
    measure("python task (one module) in a worker", rounds, |n| {
        run_here_or_in_worker(
            python_job(&format!("kc-py-{n}"), &small, &small_task),
            &settings,
        )
    })
    .await;
    idle_memory("python task (one module)");

    let (heavy, heavy_task) = python_heavy_package(&settings.work_root);
    measure("python task (stdlib imports) in a worker", rounds, |n| {
        run_here_or_in_worker(
            python_job(&format!("kc-heavy-{n}"), &heavy, &heavy_task),
            &settings,
        )
    })
    .await;
    idle_memory("python task (stdlib imports)");
}

/// CLOACINA-T-1159: the hand-over of a warm worker, and the p99 that the
/// job cap gives. 300 empty firings on one key, then 300 that each write
/// a temp file, with the default cap of 100 jobs. Run it by hand:
/// `cargo test -p cloacina-agent -- --ignored --nocapture warm_hand_over_cost`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, run by hand"]
async fn warm_hand_over_cost() {
    fn stats(label: &str, mut times: Vec<Duration>, cold: u64) {
        times.sort();
        let n = times.len();
        println!(
            "T1159 {label} (n={n}): min {:?}, p50 {:?}, p90 {:?}, p99 {:?}, max {:?}, \
             cold starts after the first {cold}",
            times[0],
            times[n / 2],
            times[n * 9 / 10],
            times[(n * 99 / 100).min(n - 1)],
            times[n - 1],
        );
    }
    let rounds = 300;
    for (label, write) in [("empty job", false), ("job that writes a temp file", true)] {
        let settings = warm_settings(&format!("t1159-{write}"), warm_config());
        let one = |n: usize| {
            let action = if write {
                TestAction::WriteTemp {
                    file: format!("f-{n}"),
                }
            } else {
                TestAction::Block { ms: 0 }
            };
            let mut one = job(&format!("h-{write}-{n}"), action);
            one.package.digest = format!("t1159-{write}");
            one
        };
        // The first job starts the worker; it is not counted.
        success(run_here_or_in_worker(one(usize::MAX), &settings).await);
        let mut times = Vec::with_capacity(rounds);
        for n in 0..rounds {
            let at = std::time::Instant::now();
            let end = run_here_or_in_worker(one(n), &settings).await;
            times.push(at.elapsed());
            success(end);
            // A gap between firings, as a reactor has.
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        stats(label, times, counts(&settings).cold_starts - 1);
    }
}
