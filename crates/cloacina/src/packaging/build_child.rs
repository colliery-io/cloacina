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

//! The one place that makes a child process for a package build
//! (CLOACINA-T-1054).
//!
//! A package build starts `cargo` several times. It fetches, it builds, it
//! reads the dependency graph, it builds a provider crate and it runs the
//! manifest binary of the provider. Some of these run code that the package
//! author wrote. In the compiler service the author is a tenant, and the
//! environment of the compiler holds `DATABASE_URL`. So [`build_child_command`]
//! makes every such child. No other code in the compiler or in this
//! `packaging` module calls `Command::new`: a test checks the source.
//!
//! A [`ChildPolicy`] sets the limits of the child:
//!
//! - [`ChildPolicy::confined`] — the posture of the compiler. The child starts
//!   with an empty environment. It gets the names of [`CHILD_ENV_ALLOWLIST`]
//!   from the parent and the variables that the policy sets by name. It also
//!   gets a time limit, resource limits (Linux) and its own process group.
//!   So a time-out kills the group.
//!   A [`ChildStep::Resolve`] child (one that downloads and runs no package
//!   code) also gets the names of [`RESOLVE_ENV_ALLOWLIST`].
//! - `ChildPolicy::inherit` — the author's own machine (`cloacinactl`,
//!   tests). The child gets the caller's environment and no limit.
//! - [`ChildPolicy::worker`] — a task worker of a fleet agent
//!   (CLOACINA-T-1028). The child gets the caller's environment, resource
//!   limits (Linux) and its own process group. The agent holds the clock and
//!   kills the group with [`kill_child_group`].
//!
//! This is not a sandbox. A confined child still has the compiler's user id,
//! filesystem and network.
//!
//! [`build_child_command`]: <crate::packaging::build_child::build_child_command>
//! [`ChildPolicy`]: <crate::packaging::build_child::ChildPolicy>
//! [`ChildPolicy::confined`]: <crate::packaging::build_child::ChildPolicy::confined>
//! [`ChildPolicy::worker`]: <crate::packaging::build_child::ChildPolicy::worker>
//! [`CHILD_ENV_ALLOWLIST`]: <crate::packaging::build_child::CHILD_ENV_ALLOWLIST>
//! [`ChildStep::Resolve`]: <crate::packaging::build_child::ChildStep::Resolve>
//! [`RESOLVE_ENV_ALLOWLIST`]: <crate::packaging::build_child::RESOLVE_ENV_ALLOWLIST>
//! [`kill_child_group`]: <crate::packaging::build_child::kill_child_group>

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Variables a confined child takes from the parent process. The child gets
/// no other variable of the parent.
pub const CHILD_ENV_ALLOWLIST: &[&str] = &[
    // Locate cargo, rustc, cc and friends.
    "PATH",
    // cargo and rustup fall back to ~/.cargo and ~/.rustup through HOME.
    "HOME",
    // Operator-pinned toolchain and registry locations.
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    // Scratch space and terminal niceties.
    "TMPDIR",
    "TERM",
    // Operator override for the debuginfo level of built packages.
    "CARGO_PROFILE_DEV_DEBUG",
];

/// Extra variables for a confined [`ChildStep::Resolve`] child: `cargo fetch`
/// and `cargo metadata` download crates, so they need the operator's proxy,
/// certificate and cargo network settings. No registry token is on the list:
/// registry credentials belong in the cargo home's files.
pub const RESOLVE_ENV_ALLOWLIST: &[&str] = &[
    // Proxies (curl and cargo read both spellings).
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    // Certificate stores.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    // Cargo's own network settings.
    "CARGO_HTTP_PROXY",
    "CARGO_HTTP_CAINFO",
    "CARGO_HTTP_TIMEOUT",
    "CARGO_HTTP_MULTIPLEXING",
    "CARGO_NET_RETRY",
    "CARGO_NET_GIT_FETCH_WITH_CLI",
    "CARGO_NET_OFFLINE",
    "CARGO_REGISTRIES_CRATES_IO_PROTOCOL",
];

/// What a child does, as far as its environment goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildStep {
    /// Resolves and downloads dependencies and runs no package code
    /// (`cargo fetch`, `cargo metadata`).
    Resolve,
    /// Builds or runs package code (`cargo build`, `cargo run`).
    Build,
}

/// Kernel resource ceilings for a confined child, set with `setrlimit` before
/// `exec`. Applied on Linux only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildRlimits {
    /// `RLIMIT_CPU`, CPU-seconds.
    pub cpu_s: u64,
    /// `RLIMIT_AS`, bytes of address space. With
    /// [`ChildPolicy::limit_writable_memory`] it is `RLIMIT_DATA`.
    pub mem_bytes: u64,
    /// `RLIMIT_NOFILE`, open file descriptors.
    pub files: u64,
    /// `RLIMIT_NPROC`, processes of the user.
    pub procs: u64,
}

/// The limits of a build child. See the module docs.
#[derive(Debug, Clone)]
pub struct ChildPolicy {
    confined: bool,
    own_group: bool,
    env: Vec<(OsString, OsString)>,
    timeout: Option<Duration>,
    rlimits: Option<ChildRlimits>,
    /// `ChildRlimits::mem_bytes` is `RLIMIT_DATA`, not `RLIMIT_AS`.
    limit_writable_memory: bool,
    /// A dev stack only (CLOACINA-T-0887): the cloacina checkout whose crates
    /// a provider build takes in place of those of crates.io.
    dev_workspace: Option<std::path::PathBuf>,
}

impl ChildPolicy {
    /// The caller's own code on the caller's own machine: the child gets the
    /// whole environment, no time limit and no resource limit.
    #[cfg(any(test, feature = "constructor-packaging"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn inherit() -> Self {
        Self {
            confined: false,
            own_group: false,
            env: Vec::new(),
            timeout: None,
            rlimits: None,
            limit_writable_memory: false,
            dev_workspace: None,
        }
    }

    /// Code of another party (a package of a tenant in the compiler service).
    /// The child gets an empty environment plus the allowlist, and its own
    /// process group. `timeout` is the wall-clock limit and `rlimits` are the
    /// kernel ceilings.
    pub fn confined(timeout: Duration, rlimits: ChildRlimits) -> Self {
        Self {
            confined: true,
            own_group: true,
            env: Vec::new(),
            timeout: Some(timeout),
            rlimits: Some(rlimits),
            limit_writable_memory: false,
            dev_workspace: None,
        }
    }

    /// A task worker of a fleet agent (CLOACINA-T-1028): the caller's
    /// environment and stdio, `rlimits` as the kernel ceilings, an own
    /// process group. No time limit here: the agent holds the task's clock
    /// and kills the group with [`kill_child_group`].
    ///
    /// The child keeps the environment because a task reads it: a cloud
    /// identity, a proxy, a time zone. The agent takes its own key out of its
    /// environment at start.
    pub fn worker(rlimits: ChildRlimits) -> Self {
        Self {
            confined: false,
            own_group: true,
            env: Vec::new(),
            timeout: None,
            rlimits: Some(rlimits),
            limit_writable_memory: false,
            dev_workspace: None,
        }
    }

    /// Give the child one more variable, by name. A later value for the same
    /// name wins.
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env
            .push((key.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    /// Limits the writable memory of the child, not its address space
    /// (CLOACINA-T-1625). `ChildRlimits::mem_bytes` becomes `RLIMIT_DATA`: the
    /// heap and each private writable mapping. The address space has no limit.
    ///
    /// It is for a child that runs WASM guests. The WASM engine reserves more
    /// than 4 GiB of address space for the memory of each guest and uses little of it.
    /// The kernel counts a reservation in `RLIMIT_AS` and not in
    /// `RLIMIT_DATA`. `RLIMIT_DATA` does not count shared memory.
    pub fn limit_writable_memory(mut self) -> Self {
        self.limit_writable_memory = true;
        self
    }

    /// Lowers each resource limit to the hard limit of the calling process,
    /// where that is lower. A process without privileges cannot give a child
    /// a hard limit above its own: `setrlimit` fails and the child does not
    /// start. `u64::MAX` in a limit therefore means "the caller's own limit".
    ///
    /// The log has one warning for each limit that this function lowers, for the
    /// life of the process. Call it after
    /// [`limit_writable_memory`](Self::limit_writable_memory), which decides
    /// the kind of the memory limit.
    ///
    /// Not Linux: the limits stay as they are (no system other than Linux
    /// applies them).
    pub fn capped_at_own_limits(self) -> Self {
        #[cfg(target_os = "linux")]
        {
            let mut policy = self;
            let memory = policy.memory_resource();
            if let Some(limits) = &mut policy.rlimits {
                limits.cpu_s = own_limit(libc::RLIMIT_CPU, "RLIMIT_CPU", limits.cpu_s);
                limits.mem_bytes = own_limit(memory.0, memory.1, limits.mem_bytes);
                limits.files = own_limit(libc::RLIMIT_NOFILE, "RLIMIT_NOFILE", limits.files);
                limits.procs = own_limit(libc::RLIMIT_NPROC, "RLIMIT_NPROC", limits.procs);
            }
            policy
        }
        #[cfg(not(target_os = "linux"))]
        {
            self
        }
    }

    /// The kernel resource of `ChildRlimits::mem_bytes`, and its name.
    #[cfg(target_os = "linux")]
    fn memory_resource(&self) -> (libc::__rlimit_resource_t, &'static str) {
        if self.limit_writable_memory {
            (libc::RLIMIT_DATA, "RLIMIT_DATA")
        } else {
            (libc::RLIMIT_AS, "RLIMIT_AS")
        }
    }

    /// A dev stack only: build a provider of the package against the crates
    /// of the cloacina checkout `workspace` (see [`inject_dev_patch`]).
    pub fn dev_workspace(mut self, workspace: impl Into<std::path::PathBuf>) -> Self {
        self.dev_workspace = Some(workspace.into());
        self
    }

    /// The checkout of [`dev_workspace`](Self::dev_workspace), if any.
    #[cfg(feature = "constructor-packaging")]
    pub(crate) fn dev_workspace_path(&self) -> Option<&std::path::Path> {
        self.dev_workspace.as_deref()
    }

    /// True for a [`ChildPolicy::confined`] policy.
    pub fn is_confined(&self) -> bool {
        self.confined
    }

    /// The wall-clock limit, if any.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// The value a [`ChildStep::Build`] child sees for `key`: the value the
    /// policy sets, else the parent's value when the child inherits that name.
    /// Used to find where a child wrote (`CARGO_TARGET_DIR`).
    #[cfg(any(test, feature = "constructor-packaging"))]
    pub(crate) fn env_value(&self, key: &str) -> Option<OsString> {
        if let Some((_, v)) = self.env.iter().rev().find(|(k, _)| k == key) {
            return Some(v.clone());
        }
        if self.confined && !CHILD_ENV_ALLOWLIST.contains(&key) {
            return None;
        }
        std::env::var_os(key)
    }
}

/// DEV ESCAPE HATCH (CLOACINA-T-0887): write a `[patch.crates-io]` section
/// into the `Cargo.toml` of `source_dir` that maps every crate of the
/// cloacina checkout (`<workspace>/crates/*`) to its path. A crate with
/// crates.io version deps (`cloacina-macros = "0.x"`) then builds against
/// the local crates, released or not. Not for production: only dev and e2e
/// stacks set `--dev-workspace`.
pub fn inject_dev_patch(source_dir: &std::path::Path, workspace: &std::path::Path) {
    let crates_dir = workspace.join("crates");
    let Ok(entries) = std::fs::read_dir(&crates_dir) else {
        return;
    };
    let mut patches = toml::value::Table::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(raw) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
            continue;
        };
        let Ok(doc) = raw.parse::<toml::Table>().map(toml::Value::Table) else {
            continue;
        };
        if let Some(name) = doc
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        {
            let mut spec = toml::value::Table::new();
            spec.insert(
                "path".into(),
                toml::Value::String(dir.to_string_lossy().to_string()),
            );
            patches.insert(name.to_string(), toml::Value::Table(spec));
        }
    }
    if patches.is_empty() {
        return;
    }
    let manifest_path = source_dir.join("Cargo.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return;
    };
    let Ok(mut doc) = raw.parse::<toml::Table>().map(toml::Value::Table) else {
        return;
    };
    let Some(root) = doc.as_table_mut() else {
        return;
    };
    let patch = root
        .entry("patch")
        .or_insert_with(|| toml::Value::Table(Default::default()));
    if let Some(patch) = patch.as_table_mut() {
        patch.insert("crates-io".into(), toml::Value::Table(patches));
    }
    if let Ok(out) = toml::to_string(&doc) {
        let _ = std::fs::write(&manifest_path, out);
        tracing::info!(
            dir = %source_dir.display(),
            workspace = %workspace.display(),
            "DEV: injected [patch.crates-io] -> local workspace crates (CLOACI-T-0887 --dev-workspace)"
        );
    }
}

/// DEV ESCAPE HATCH: put the versions of the checkout `workspace` in the
/// manifest of the provider crate in `source_dir` (CLOACINA-T-1734). The
/// function changes the dependencies on cloacina crates and on fidius crates.
///
/// A provider in the source tree names the last released core until its next
/// release. The patch of [`inject_dev_patch`] applies only to a version in that
/// range. And a host opens only a native library of its own fidius version.
#[cfg(any(test, feature = "constructor-packaging"))]
pub(crate) fn use_checkout_versions(source_dir: &std::path::Path, workspace: &std::path::Path) {
    let read = |path: &std::path::Path| {
        std::fs::read_to_string(path)
            .ok()?
            .parse::<toml::Table>()
            .ok()
    };
    let manifest_path = source_dir.join("Cargo.toml");
    let (Some(checkout), Some(mut doc)) =
        (read(&workspace.join("Cargo.toml")), read(&manifest_path))
    else {
        return;
    };
    let Some(root) = checkout.get("workspace") else {
        return;
    };
    let core = root
        .get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .map(|v| format!("={v}"));
    let version_of = |name: &str| {
        if workspace.join("crates").join(name).is_dir() {
            return core.clone();
        }
        let pin = root.get("dependencies")?.get(fidius_pin(name)?)?;
        let version = pin.as_str().or_else(|| pin.get("version")?.as_str())?;
        Some(version.to_string())
    };
    set_dependency_versions(&mut doc, &version_of);
    if let Some(targets) = doc.get_mut("target").and_then(|t| t.as_table_mut()) {
        for (_, target) in targets.iter_mut() {
            if let Some(target) = target.as_table_mut() {
                set_dependency_versions(target, &version_of);
            }
        }
    }
    if let Ok(out) = toml::to_string(&doc) {
        let _ = std::fs::write(&manifest_path, out);
    }
}

/// The dependency of the checkout that has the version of the fidius crate
/// `name`. All fidius crates have one version, and the checkout does not name
/// `fidius-guest`.
#[cfg(any(test, feature = "constructor-packaging"))]
fn fidius_pin(name: &str) -> Option<&'static str> {
    name.starts_with("fidius").then_some("fidius-core")
}

/// Set the version of each dependency of `table` that `version_of` knows. A
/// `path` dependency has none and stays as it is.
#[cfg(any(test, feature = "constructor-packaging"))]
fn set_dependency_versions(table: &mut toml::Table, version_of: &dyn Fn(&str) -> Option<String>) {
    for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let Some(deps) = table.get_mut(kind).and_then(|d| d.as_table_mut()) else {
            continue;
        };
        for (name, spec) in deps.iter_mut() {
            let Some(version) = version_of(name) else {
                continue;
            };
            match spec {
                toml::Value::String(v) => *v = version,
                toml::Value::Table(t) if t.contains_key("version") => {
                    t.insert("version".into(), toml::Value::String(version));
                }
                _ => {}
            }
        }
    }
}

/// Make the command for one build child. This is the only `Command::new` for
/// package builds: see the module docs.
///
/// The caller adds arguments, the current directory and stdio. Then it runs
/// the command with [`run_build_child`], which blocks the thread. Or it makes
/// a `tokio::process::Command` of it and applies [`ChildPolicy::timeout`]
/// itself, with [`kill_child_group`].
pub fn build_child_command(program: &str, policy: &ChildPolicy, step: ChildStep) -> Command {
    let mut cmd = Command::new(program);
    if policy.confined {
        cmd.env_clear();
        for key in CHILD_ENV_ALLOWLIST {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        if step == ChildStep::Resolve {
            for key in RESOLVE_ENV_ALLOWLIST {
                if let Some(val) = std::env::var_os(key) {
                    cmd.env(key, val);
                }
            }
        }
        cmd.stdin(Stdio::null());
    }
    #[cfg(unix)]
    if policy.own_group {
        use std::os::unix::process::CommandExt;
        // Own process group: a time-out kills cargo and what it started
        // (rustc, build scripts, a provider's manifest binary) together. For
        // a task worker: the worker and what the task started.
        cmd.process_group(0);
    }
    for (key, val) in &policy.env {
        cmd.env(key, val);
    }
    if let Some(rlimits) = &policy.rlimits {
        #[cfg(target_os = "linux")]
        apply_rlimits(&mut cmd, rlimits, policy.memory_resource().0);
        // The server and the compiler run on Linux; other systems are
        // development hosts, where the policy holds the limits only.
        #[cfg(not(target_os = "linux"))]
        let _ = rlimits;
    }
    cmd
}

/// `asked`, or the hard limit of this process for `resource` when that is
/// lower. The first time that it lowers a limit, the log says so.
#[cfg(target_os = "linux")]
fn own_limit(resource: libc::__rlimit_resource_t, name: &'static str, asked: u64) -> u64 {
    static SAID: parking_lot::Mutex<Vec<&'static str>> = parking_lot::Mutex::new(Vec::new());
    let mut own = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes one `rlimit` to the pointer.
    if unsafe { libc::getrlimit(resource, &mut own) } != 0 || asked <= own.rlim_max {
        return asked;
    }
    let mut said = SAID.lock();
    if asked != u64::MAX && !said.contains(&name) {
        said.push(name);
        tracing::warn!(
            limit = name,
            asked,
            hard_limit = own.rlim_max,
            "the child processes get {name}={} and not {asked}: it is the hard limit of this process",
            own.rlim_max
        );
    }
    own.rlim_max
}

/// Install a `pre_exec` hook that calls `setrlimit` for each limit. The kernel
/// then enforces the ceiling on the child and on what it starts.
///
/// The closure runs after fork and before exec. It calls only `setrlimit`,
/// which is async-signal-safe; it does not allocate. On failure the spawn
/// fails.
#[cfg(target_os = "linux")]
fn apply_rlimits(cmd: &mut Command, rlimits: &ChildRlimits, memory: libc::__rlimit_resource_t) {
    use std::os::unix::process::CommandExt;

    let ChildRlimits {
        cpu_s,
        mem_bytes,
        files,
        procs,
    } = *rlimits;
    // SAFETY: the closure runs post-fork, pre-exec. It calls only
    // `libc::setrlimit`, async-signal-safe per POSIX. No allocation, no
    // locks, no Rust-side panic paths.
    unsafe {
        cmd.pre_exec(move || {
            let set = |resource: libc::__rlimit_resource_t, val: u64| -> std::io::Result<()> {
                let rlim = libc::rlimit {
                    rlim_cur: val,
                    rlim_max: val,
                };
                if libc::setrlimit(resource, &rlim) != 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            };
            set(libc::RLIMIT_CPU, cpu_s)?;
            set(memory, mem_bytes)?;
            set(libc::RLIMIT_NOFILE, files)?;
            set(libc::RLIMIT_NPROC, procs)?;
            Ok(())
        });
    }
}

/// SIGKILL the process group of a child. `pid` is the child's pid, which is
/// also its group id ([`build_child_command`] makes it a group leader). Call
/// it only for a child of a confined or a worker policy: a child of
/// `ChildPolicy::inherit` is in the caller's own group.
#[cfg(unix)]
pub fn kill_child_group(pid: u32) {
    if pid == 0 {
        return;
    }
    // SAFETY: `killpg` has no memory-safety preconditions.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

/// Not Unix: no process groups; the caller kills the child itself.
#[cfg(not(unix))]
pub fn kill_child_group(_pid: u32) {}

/// What a finished child left.
#[derive(Debug)]
pub struct ChildOutput {
    /// The exit status.
    pub status: ExitStatus,
    /// Captured stdout (empty when not captured).
    pub stdout: Vec<u8>,
    /// Captured stderr (empty when not captured).
    pub stderr: Vec<u8>,
}

/// Why [`run_build_child`] gave no output.
#[derive(Debug, thiserror::Error)]
pub enum ChildError {
    /// The program did not start.
    #[error("spawn failed: {0}")]
    Spawn(std::io::Error),
    /// Waiting for the child failed.
    #[error("wait failed: {0}")]
    Wait(std::io::Error),
    /// The child, or a process that kept its output open, outlived the time
    /// limit. [`run_build_child`] killed the process group.
    #[error("timed out after {0:?}")]
    TimedOut(Duration),
}

/// Run a command made by [`build_child_command`] to its end, on the calling
/// thread, under the policy's time limit.
///
/// `capture` pipes stdout and stderr into the result; without it the child
/// writes to the stdout and stderr of the caller. At the time limit, the
/// function kills the process group of the child and returns
/// [`ChildError::TimedOut`]. The limit also covers the output. A process that
/// outlives the child and holds its pipes cannot make the caller wait.
///
/// # Errors
/// Returns `Spawn` when the program does not start, and `Wait` when the wait for the child
/// fails.
/// Returns `TimedOut` when the child or its output outlives the time limit of `policy`.
pub fn run_build_child(
    mut cmd: Command,
    policy: &ChildPolicy,
    capture: bool,
) -> Result<ChildOutput, ChildError> {
    if capture {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let deadline = policy.timeout.map(|t| (t, Instant::now() + t));
    let mut child = cmd.spawn().map_err(ChildError::Spawn)?;
    let pid = child.id();
    let kill_group = |pid: u32| {
        if policy.own_group {
            kill_child_group(pid);
        }
    };

    // Drain the pipes on threads, so a chatty child never blocks on a full pipe.
    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    let mut readers = 0;
    if let Some(mut out) = child.stdout.take() {
        let tx = tx.clone();
        readers += 1;
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            let _ = tx.send((true, buf));
        });
    }
    if let Some(mut err) = child.stderr.take() {
        let tx = tx.clone();
        readers += 1;
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            let _ = tx.send((false, buf));
        });
    }
    drop(tx);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                kill_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(ChildError::Wait(e));
            }
        }
        if let Some((limit, at)) = deadline
            && Instant::now() >= at
        {
            kill_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            return Err(ChildError::TimedOut(limit));
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for _ in 0..readers {
        let got = match deadline {
            Some((limit, at)) => {
                match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(got) => Some(got),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        kill_group(pid);
                        return Err(ChildError::TimedOut(limit));
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            }
            None => rx.recv().ok(),
        };
        match got {
            Some((true, buf)) => stdout = buf,
            Some((false, buf)) => stderr = buf,
            None => break,
        }
    }

    Ok(ChildOutput {
        status,
        stdout,
        stderr,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serial_test::serial;

    fn test_rlimits() -> ChildRlimits {
        ChildRlimits {
            cpu_s: 600,
            mem_bytes: 8 * 1024 * 1024 * 1024,
            files: 4096,
            procs: 4096,
        }
    }

    fn confined(timeout: Duration) -> ChildPolicy {
        ChildPolicy::confined(timeout, test_rlimits())
    }

    /// Print the environment of a child made with `policy` for `step`.
    fn child_env(policy: &ChildPolicy, step: ChildStep) -> String {
        let cmd = build_child_command("env", policy, step);
        let out = run_build_child(cmd, policy, true).expect("run `env`");
        assert!(out.status.success(), "`env` exited nonzero");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn has_var(printed: &str, key: &str) -> bool {
        let prefix = format!("{key}=");
        printed.lines().any(|l| l.starts_with(&prefix))
    }

    /// CLOACINA-T-1734: a provider that names the last released core and its
    /// fidius builds with the versions of the checkout.
    #[test]
    fn a_provider_takes_the_versions_of_the_checkout() {
        let checkout = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(checkout.path().join("crates/cloacina-macros")).unwrap();
        std::fs::write(
            checkout.path().join("Cargo.toml"),
            "[workspace.package]\nversion = \"0.16.0\"\n\
             [workspace.dependencies]\nfidius-core = { version = \"=0.7.1\" }\n",
        )
        .unwrap();
        let provider = tempfile::TempDir::new().unwrap();
        std::fs::write(
            provider.path().join("Cargo.toml"),
            "[dependencies]\ncloacina-macros = \"0.15\"\nserde = \"1\"\n\
             fidius-core = { version = \"=0.6.1\", features = [\"async\"] }\n\
             [target.'cfg(target_arch = \"wasm32\")'.dependencies]\n\
             fidius-guest = \"=0.6.1\"\n",
        )
        .unwrap();

        use_checkout_versions(provider.path(), checkout.path());

        let doc = std::fs::read_to_string(provider.path().join("Cargo.toml"))
            .unwrap()
            .parse::<toml::Table>()
            .unwrap();
        let deps = &doc["dependencies"];
        assert_eq!(deps["cloacina-macros"].as_str(), Some("=0.16.0"));
        assert_eq!(deps["serde"].as_str(), Some("1"));
        assert_eq!(deps["fidius-core"]["version"].as_str(), Some("=0.7.1"));
        assert!(deps["fidius-core"]["features"].is_array());
        let wasm = &doc["target"]["cfg(target_arch = \"wasm32\")"]["dependencies"];
        assert_eq!(wasm["fidius-guest"].as_str(), Some("=0.7.1"));
    }

    /// CLOACINA-T-1054: a confined child sees none of the parent's variables
    /// outside the allowlist, for either step. The parent here holds a
    /// database URL, a marker and a registry token.
    #[test]
    #[serial]
    fn confined_child_sees_none_of_the_parent_secrets() {
        let secrets = [
            ("DATABASE_URL", "postgres://user:secret@host/db"),
            ("CLOACINA_T_1054_MARKER", "parent-only"),
            ("CLOACINA_SECRET_KEK", "kek"),
            ("CLOACINA_BUILDER_KEY", "builder"),
            ("CARGO_REGISTRY_TOKEN", "token"),
        ];
        for (k, v) in secrets {
            // SAFETY: serial test; no other thread of this test reads the env.
            unsafe { std::env::set_var(k, v) };
        }

        let policy = confined(Duration::from_secs(30));
        for step in [ChildStep::Build, ChildStep::Resolve] {
            let printed = child_env(&policy, step);
            for (k, _) in secrets {
                assert!(
                    !has_var(&printed, k),
                    "{k} reached a {step:?} child:\n{printed}"
                );
            }
            assert!(has_var(&printed, "PATH"), "PATH must pass:\n{printed}");
            // Every name the child has is on a list.
            for line in printed.lines() {
                let Some((name, _)) = line.split_once('=') else {
                    continue;
                };
                assert!(
                    CHILD_ENV_ALLOWLIST.contains(&name) || RESOLVE_ENV_ALLOWLIST.contains(&name),
                    "{name} is in a {step:?} child and on no list:\n{printed}"
                );
            }
        }

        for (k, _) in secrets {
            // SAFETY: as above.
            unsafe { std::env::remove_var(k) };
        }
    }

    /// The network variables reach a resolve child and not a build child.
    #[test]
    #[serial]
    fn network_variables_reach_the_resolve_step_only() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("HTTPS_PROXY", "http://proxy.example:3128") };
        unsafe { std::env::set_var("CARGO_NET_RETRY", "10") };

        let policy = confined(Duration::from_secs(30));
        let resolve = child_env(&policy, ChildStep::Resolve);
        let build = child_env(&policy, ChildStep::Build);

        // SAFETY: as above.
        unsafe { std::env::remove_var("HTTPS_PROXY") };
        unsafe { std::env::remove_var("CARGO_NET_RETRY") };

        assert!(has_var(&resolve, "HTTPS_PROXY"), "{resolve}");
        assert!(has_var(&resolve, "CARGO_NET_RETRY"), "{resolve}");
        assert!(!has_var(&build, "HTTPS_PROXY"), "{build}");
        assert!(!has_var(&build, "CARGO_NET_RETRY"), "{build}");
    }

    /// A variable the policy names reaches the child, and `env_value` tells
    /// the caller the same value.
    #[test]
    #[serial]
    fn policy_variables_reach_the_child_by_name() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("CARGO_TARGET_DIR", "/parent/target") };
        let bare = confined(Duration::from_secs(30));
        let named = bare.clone().env("CARGO_TARGET_DIR", "/policy/target");
        let bare_env = child_env(&bare, ChildStep::Build);
        let named_env = child_env(&named, ChildStep::Build);
        let inherit_value = ChildPolicy::inherit().env_value("CARGO_TARGET_DIR");
        // SAFETY: as above.
        unsafe { std::env::remove_var("CARGO_TARGET_DIR") };

        assert!(!has_var(&bare_env, "CARGO_TARGET_DIR"), "{bare_env}");
        assert_eq!(bare.env_value("CARGO_TARGET_DIR"), None);
        assert!(
            named_env
                .lines()
                .any(|l| l == "CARGO_TARGET_DIR=/policy/target"),
            "{named_env}"
        );
        assert_eq!(
            named.env_value("CARGO_TARGET_DIR"),
            Some(OsString::from("/policy/target"))
        );
        assert_eq!(inherit_value, Some(OsString::from("/parent/target")));
    }

    /// An inherit child keeps the caller's environment (the author's machine).
    #[test]
    #[serial]
    fn inherit_child_keeps_the_caller_environment() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("CLOACINA_T_1054_MARKER", "parent-only") };
        let printed = child_env(&ChildPolicy::inherit(), ChildStep::Build);
        // SAFETY: as above.
        unsafe { std::env::remove_var("CLOACINA_T_1054_MARKER") };
        assert!(has_var(&printed, "CLOACINA_T_1054_MARKER"), "{printed}");
    }

    /// CLOACINA-T-1028: a task worker keeps the environment of the caller,
    /// because a task reads it. It leads its own process group. So the agent
    /// can kill it and the processes that it started.
    #[test]
    #[serial]
    fn worker_child_keeps_the_environment_and_leads_its_own_group() {
        // SAFETY: serial test; no other thread of this test reads the env.
        unsafe { std::env::set_var("CLOACINA_T_1028_MARKER", "from-the-agent") };
        let policy = ChildPolicy::worker(test_rlimits()).capped_at_own_limits();
        let printed = child_env(&policy, ChildStep::Build);
        // SAFETY: as above.
        unsafe { std::env::remove_var("CLOACINA_T_1028_MARKER") };
        assert!(has_var(&printed, "CLOACINA_T_1028_MARKER"), "{printed}");
        assert_eq!(policy.timeout(), None);
        assert!(!policy.is_confined());

        let mut cmd = build_child_command("sh", &policy, ChildStep::Build);
        cmd.args(["-c", "sleep 30 & echo $!; wait"]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn sh");
        let mut out = child.stdout.take().expect("stdout");
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut out), &mut line)
            .expect("read the sleeper's pid");
        let sleeper: libc::pid_t = line.trim().parse().expect("pid");
        // SAFETY: `getpgid` has no memory-safety preconditions.
        let group = unsafe { libc::getpgid(sleeper) };
        assert_eq!(
            group,
            child.id() as libc::pid_t,
            "the worker leads the group"
        );

        kill_child_group(child.id());
        let _ = child.wait();
        let gone = (0..200).any(|_| {
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(sleeper, 0) } == 0;
            if alive {
                std::thread::sleep(Duration::from_millis(25));
            }
            !alive
        });
        assert!(gone, "the sleeper {sleeper} outlived the group kill");
    }

    /// `capped_at_own_limits` lowers a limit above the hard limit of the
    /// caller to that hard limit, so the child can start. `u64::MAX` asks for the caller's own limit.
    #[test]
    fn rlimits_are_capped_at_the_callers_own() {
        let asked = ChildRlimits {
            cpu_s: u64::MAX,
            mem_bytes: u64::MAX,
            files: u64::MAX,
            procs: u64::MAX,
        };
        for policy in [
            ChildPolicy::worker(asked),
            ChildPolicy::worker(asked).limit_writable_memory(),
        ] {
            let policy = policy.capped_at_own_limits();
            let cmd = build_child_command("true", &policy, ChildStep::Build);
            let out = run_build_child(cmd, &policy, true).expect("the child starts");
            assert!(out.status.success());
        }
        let small = ChildPolicy::worker(test_rlimits())
            .capped_at_own_limits()
            .rlimits
            .expect("the limits");
        assert!(small.files <= 4096 && small.procs <= 4096);
    }

    /// CLOACINA-T-1625: the memory limit of a child is its address space, or
    /// its writable memory when the policy says so. The shell reads its own limits.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_memory_limit_is_address_space_or_writable_memory() {
        let limits = |policy: &ChildPolicy| {
            let mut cmd = build_child_command("bash", policy, ChildStep::Build);
            cmd.args(["-c", "ulimit -v; ulimit -d"]);
            let out = run_build_child(cmd, policy, true).expect("run the shell");
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let eight_gib_in_kib = (8 * 1024 * 1024).to_string();
        let policy = confined(Duration::from_secs(30));
        assert_eq!(limits(&policy)[0], eight_gib_in_kib, "the address space");
        assert_ne!(limits(&policy)[1], eight_gib_in_kib, "the writable memory");
        let policy = policy.limit_writable_memory();
        assert_ne!(limits(&policy)[0], eight_gib_in_kib, "the address space");
        assert_eq!(limits(&policy)[1], eight_gib_in_kib, "the writable memory");
    }

    /// `run_build_child` kills a child that sleeps past the time limit, and
    /// reports it.
    #[test]
    fn child_past_the_time_limit_is_killed() {
        let policy = confined(Duration::from_millis(500));
        let mut cmd = build_child_command("sleep", &policy, ChildStep::Build);
        cmd.arg("30");
        let started = Instant::now();
        let err = run_build_child(cmd, &policy, true).expect_err("must time out");
        let elapsed = started.elapsed();
        assert!(matches!(err, ChildError::TimedOut(_)), "got {err:?}");
        assert!(
            elapsed < Duration::from_secs(10),
            "the kill took {elapsed:?}"
        );
    }

    /// The group kill also stops what the child started. A shell starts a
    /// sleeper and waits; the kill stops both, and the pipes close.
    #[cfg(unix)]
    #[test]
    fn time_limit_kills_the_process_group() {
        let policy = confined(Duration::from_millis(500));
        let mut cmd = build_child_command("sh", &policy, ChildStep::Build);
        cmd.args(["-c", "sleep 30 & echo $!; wait"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn sh");
        let mut out = child.stdout.take().expect("stdout");
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut out), &mut line)
            .expect("read the sleeper's pid");
        let sleeper: libc::pid_t = line.trim().parse().expect("pid");

        kill_child_group(child.id());
        let _ = child.wait();

        // The sleeper is a child of the dead shell; once killed it is reaped
        // by init, and `kill(pid, 0)` fails.
        let gone = (0..200).any(|_| {
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(sleeper, 0) } == 0;
            if alive {
                std::thread::sleep(Duration::from_millis(25));
            }
            !alive
        });
        assert!(gone, "the sleeper {sleeper} outlived the group kill");
    }

    /// A process that outlives the child and holds its stdout does not keep
    /// the caller past the time limit.
    #[cfg(unix)]
    #[test]
    fn time_limit_covers_a_held_pipe() {
        let policy = confined(Duration::from_millis(500));
        let mut cmd = build_child_command("sh", &policy, ChildStep::Build);
        // The shell exits at once; the sleeper keeps the pipe.
        cmd.args(["-c", "sleep 30 & exit 0"]);
        let started = Instant::now();
        let err = run_build_child(cmd, &policy, true).expect_err("must time out");
        assert!(matches!(err, ChildError::TimedOut(_)), "got {err:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// CLOACINA-T-1054: no code in this `packaging` module starts a process
    /// except through `build_child_command`. A new `Command::new` in a sibling
    /// file fails this test.
    #[test]
    fn packaging_starts_no_process_outside_this_file() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/packaging");
        let hits = command_new_sites(&dir, &["build_child.rs"]);
        assert!(
            hits.is_empty(),
            "process started outside build_child.rs:\n{}",
            hits.join("\n")
        );
    }

    /// Lines under `dir` (recursive, `.rs`) that start a process directly.
    /// Comment lines do not count. The function does not read the files that
    /// `skip` names.
    fn command_new_sites(dir: &std::path::Path, skip: &[&str]) -> Vec<String> {
        let needle = ["Command", "::", "new"].concat();
        let mut hits = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        let mut files = 0;
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).expect("read dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !name.ends_with(".rs") || skip.contains(&name) {
                    continue;
                }
                files += 1;
                let text = std::fs::read_to_string(&path).expect("read source");
                for (i, line) in text.lines().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    if line.contains(&needle) {
                        hits.push(format!("{}:{}: {}", path.display(), i + 1, line.trim()));
                    }
                }
            }
        }
        assert!(files > 0, "no source read under {}", dir.display());
        hits
    }
}
