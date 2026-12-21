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

//! `cloacinactl secret`: tenant secrets (COLLIERY-I-0132 / CLOACINA-T-0862).
//!
//! The reads give only metadata: `list` and `get` never show a value. `create`
//! and `rotate` read field VALUES from a file (`k=@path`), stdin (`k=-`), or
//! a prompt (`k` or `k=?`). They **never** read a value from an argv literal,
//! which goes into the shell history and the process table. They never print
//! a value.

use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};

use clap::{Args, Subcommand};

use crate::GlobalOpts;
use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;

#[derive(Args)]
pub(crate) struct SecretCmd {
    #[command(subcommand)]
    verb: SecretVerb,
}

#[derive(Subcommand)]
enum SecretVerb {
    /// Create a secret. Field VALUES come from a file (`k=@path`), stdin
    /// (`k=-`), or a prompt (`k` / `k=?`) — never an argv literal.
    Create {
        /// Secret name (unique within the tenant).
        name: String,
        /// Repeatable field source: `NAME=@path` (file), `NAME=-` (stdin), or
        /// `NAME` / `NAME=?` (prompt). A literal `NAME=value` is rejected so a
        /// secret never lands on the command line.
        #[arg(
            long = "field",
            short = 'f',
            value_name = "NAME=@path|NAME=-|NAME",
            required = true
        )]
        field: Vec<String>,
    },
    /// Rotate a secret's values in place (the next fire sees the new value).
    Rotate {
        name: String,
        #[arg(
            long = "field",
            short = 'f',
            value_name = "NAME=@path|NAME=-|NAME",
            required = true
        )]
        field: Vec<String>,
    },
    /// List secret metadata (names, field names, timestamps). Never shows values.
    List,
    /// Show one secret's metadata. Never shows values.
    Get { name: String },
    /// Delete a secret.
    Delete {
        name: String,
        #[arg(long)]
        force: bool,
    },
}

impl SecretCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;
        let tenant = client.ctx().tenant_segment().to_string();

        match self.verb {
            SecretVerb::Create { name, field } => {
                let fields = collect_fields(&field)?;
                let body = serde_json::json!({ "name": name, "fields": fields });
                let resp: serde_json::Value = client
                    .post(&format!("/v1/tenants/{tenant}/secrets"), &body)
                    .await?;
                render::object(&resp, output)
            }
            SecretVerb::Rotate { name, field } => {
                let fields = collect_fields(&field)?;
                let body = serde_json::json!({ "fields": fields });
                let resp: serde_json::Value = client
                    .put(&format!("/v1/tenants/{tenant}/secrets/{name}"), &body)
                    .await?;
                render::object(&resp, output)
            }
            SecretVerb::List => {
                let body: serde_json::Value =
                    client.get(&format!("/v1/tenants/{tenant}/secrets")).await?;
                render::list(&body, output)
            }
            SecretVerb::Get { name } => {
                let body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/secrets/{name}"))
                    .await?;
                render::object(&body, output)
            }
            SecretVerb::Delete { name, force } => {
                if !force {
                    crate::shared::client::confirm_destructive(&format!("delete secret {name}"))?;
                }
                client
                    .delete(&format!("/v1/tenants/{tenant}/secrets/{name}"))
                    .await?;
                println!("deleted {name}");
                Ok(())
            }
        }
    }
}

/// Parse the `--field` specs into a `{name: value}` map, and read each value
/// from its source. The function refuses a literal `NAME=value`, because a
/// value must never be on argv.
fn collect_fields(specs: &[String]) -> Result<BTreeMap<String, String>, CliError> {
    let mut out = BTreeMap::new();
    let mut stdin_used = false;
    for spec in specs {
        let (name, source) = match spec.split_once('=') {
            Some((n, s)) => (n.trim().to_string(), s.to_string()),
            // Bare `NAME` → prompt.
            None => (spec.trim().to_string(), "?".to_string()),
        };
        if name.is_empty() {
            return Err(CliError::UserError(format!(
                "invalid --field '{spec}': empty field name"
            )));
        }

        let value = if let Some(path) = source.strip_prefix('@') {
            read_file_value(path)?
        } else if source == "-" {
            if stdin_used {
                return Err(CliError::UserError(
                    "only one --field may read from stdin ('-')".into(),
                ));
            }
            stdin_used = true;
            read_stdin_value()?
        } else if source == "?" {
            prompt_value(&name)?
        } else {
            // A literal value on the command line — refuse it.
            return Err(CliError::UserError(format!(
                "field '{name}': refusing a literal value on the command line (it would leak \
                 into shell history / the process table). Use '{name}=@<file>', '{name}=-' \
                 (stdin), or '{name}' (prompt)."
            )));
        };

        out.insert(name, value);
    }
    Ok(out)
}

/// The function removes one trailing newline, because files and heredocs
/// usually add one. It keeps the rest of the content with no change.
fn strip_one_trailing_newline(mut s: String) -> String {
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    s
}

pub(crate) fn read_file_value(path: &str) -> Result<String, CliError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| CliError::UserError(format!("failed to read field file '{path}': {e}")))?;
    Ok(strip_one_trailing_newline(raw))
}

pub(crate) fn read_stdin_value() -> Result<String, CliError> {
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(CliError::Io)?;
    Ok(strip_one_trailing_newline(buf))
}

/// The prompt. The prompt text goes to stderr, so stdout stays clean in a
/// pipe. The function reads the value from stdin and never prints it. On a
/// terminal, the value does not show while the user types it
/// (CLOACINA-T-1200). From a pipe, the function reads the line as it comes.
fn prompt_value(name: &str) -> Result<String, CliError> {
    use std::io::IsTerminal;
    use std::os::fd::AsFd;

    eprint!("value for '{name}': ");
    std::io::stderr().flush().ok();
    let stdin = std::io::stdin();
    let line = if stdin.is_terminal() {
        let fd = stdin.as_fd();
        let mut lock = stdin.lock();
        read_line_without_echo(fd, &mut lock).map_err(CliError::Io)?
    } else {
        let mut line = String::new();
        stdin.lock().read_line(&mut line).map_err(CliError::Io)?;
        line
    };
    Ok(strip_one_trailing_newline(line))
}

/// Read one line from `reader`, the input of the terminal `fd`, with the
/// echo of the terminal off. The newline still shows, so the cursor moves on.
/// The old mode comes back when the read ends, also on an error.
fn read_line_without_echo(
    fd: std::os::fd::BorrowedFd<'_>,
    reader: &mut impl BufRead,
) -> std::io::Result<String> {
    use std::os::fd::AsRawFd;

    /// Puts the old mode of the terminal back on drop.
    struct Restore {
        fd: libc::c_int,
        mode: libc::termios,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: `fd` is a terminal descriptor borrowed for the read.
            unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.mode) };
        }
    }

    let raw = fd.as_raw_fd();
    // SAFETY: `termios` is plain data; tcgetattr fills it.
    let mut mode: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(raw, &mut mode) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _restore = Restore { fd: raw, mode };
    let mut hidden = mode;
    hidden.c_lflag &= !libc::ECHO;
    hidden.c_lflag |= libc::ECHONL;
    // SAFETY: as above.
    if unsafe { libc::tcsetattr(raw, libc::TCSANOW, &hidden) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

    fn echo_is_on(fd: BorrowedFd<'_>) -> bool {
        // SAFETY: `termios` is plain data; tcgetattr fills it.
        let mut mode: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut mode) }, 0);
        mode.c_lflag & libc::ECHO != 0
    }

    /// CLOACINA-T-1200: on a terminal, the typed value does not show. The echo
    /// of the terminal comes back after the read.
    #[test]
    fn a_prompted_value_is_not_echoed_on_a_terminal() {
        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        // SAFETY: openpty writes two new descriptors; null mode and size.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: both descriptors are new and owned here.
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        assert!(echo_is_on(slave.as_fd()), "a new terminal echoes");

        let input = std::fs::File::from(slave.try_clone().expect("clone slave"));
        let reader = std::thread::spawn(move || {
            let mut buffered = std::io::BufReader::new(input.try_clone().expect("clone input"));
            read_line_without_echo(input.as_fd(), &mut buffered)
        });

        // Type the value once the read has turned the echo off (or after two
        // seconds, when it never does).
        for _ in 0..200 {
            if !echo_is_on(slave.as_fd()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut keyboard = std::fs::File::from(master.try_clone().expect("clone master"));
        keyboard.write_all(b"s3cret\n").expect("type the value");

        let value = reader.join().expect("reader thread").expect("read line");
        assert_eq!(value, "s3cret\n");
        assert!(echo_is_on(slave.as_fd()), "the echo comes back");

        // What the terminal showed: everything the master side can read now.
        // SAFETY: plain fcntl on a descriptor owned here.
        unsafe {
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let mut screen = std::fs::File::from(master);
        let mut shown = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            match screen.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => shown.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
        let shown = String::from_utf8_lossy(&shown);
        assert!(
            !shown.contains("s3cret"),
            "the terminal showed the value: {shown:?}"
        );
    }
}
