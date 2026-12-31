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

//! Helpers to read and write PID files and to signal the process. The
//! `start` and `stop` verbs of the daemon, server and compiler use them.

use anyhow::{Context, Result, bail};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Write the PID of this process into `path`. Make the parent directory when
/// it does not exist.
pub(crate) fn write(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("failed to create PID file parent dir {}", parent.display())
        })?;
    }
    fs::write(path, std::process::id().to_string())
        .with_context(|| format!("failed to write PID file {}", path.display()))
}

/// Write the PID of this process into `path`, then replace this process with
/// `cmd`, a program of a cloacina crate with the same name. The function
/// returns only when the start fails. The PID file is then as it was before: a
/// failed start leaves no file, and keeps the file of a process that runs.
pub(crate) fn exec(cmd: &mut Command, path: &Path) -> anyhow::Error {
    let before = fs::read(path).ok();
    if let Err(e) = write(path) {
        return e;
    }
    let err = cmd.exec();
    let restored = match before {
        Some(content) => fs::write(path, content)
            .with_context(|| format!("failed to restore PID file {}", path.display())),
        None => remove(path),
    };
    if let Err(e) = restored {
        tracing::warn!("{e:#}");
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    if err.kind() == std::io::ErrorKind::NotFound {
        anyhow::anyhow!(
            "the program `{program}` is not on your PATH. The install script installs only \
             cloacinactl. To get the program, run `cargo install {program}@{}`, or see \
             https://colliery-io.github.io/cloacina/how-to/install/#the-server-and-compiler-binaries",
            env!("CARGO_PKG_VERSION")
        )
    } else {
        anyhow::anyhow!("failed to start {program}: {err}")
    }
}

/// Read a PID from `path`. Return an error when the file is not there or
/// is not valid.
pub(crate) fn read(path: &Path) -> Result<u32> {
    let s = fs::read_to_string(path)
        .with_context(|| format!("failed to read PID file {}", path.display()))?;
    s.trim()
        .parse::<u32>()
        .with_context(|| format!("PID file {} is malformed", path.display()))
}

/// The same with no error: `None` when the file is not there or does not
/// read.
pub(crate) fn try_read(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()
}

/// Remove the PID file. A "not found" error is not an error here.
pub(crate) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => {
            Err(anyhow::Error::new(e)
                .context(format!("failed to remove PID file {}", path.display())))
        }
    }
}

/// Send SIGTERM (or SIGKILL with `force`) to `pid`, and wait up to `timeout`
/// for the process to end.
pub(crate) fn signal_and_wait(pid: u32, force: bool, timeout: Duration) -> Result<()> {
    let signum = if force {
        libc_signal::SIGKILL
    } else {
        libc_signal::SIGTERM
    };

    // SAFETY: `kill(2)` with a valid signal number has well-defined behavior.
    let rc = unsafe { libc::kill(pid as libc::pid_t, signum) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            // Process already gone — treat as success.
            return Ok(());
        }
        bail!("failed to signal pid {pid}: {err}");
    }

    if force {
        return Ok(()); // SIGKILL is immediate; no wait.
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        // SAFETY: `kill(pid, 0)` is the canonical "does this pid exist" probe.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    bail!("pid {pid} did not exit within {timeout:?}")
}

mod libc_signal {
    pub(super) use libc::{SIGKILL, SIGTERM};
}
