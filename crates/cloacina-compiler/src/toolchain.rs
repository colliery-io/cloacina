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

//! The Rust toolchain of the builds (CLOACINA-T-1643).
//!
//! The compiler runs the `cargo` and the `rustc` of its `PATH`. With rustup,
//! that is the default toolchain of the machine, or the toolchain of
//! `RUSTUP_TOOLCHAIN` in the environment of the compiler. The Cloacina
//! crates that a Rust package builds against need at least [`MIN_RUSTC`].
//! With an older `rustc`, cargo refuses each Rust build.
//!
//! - At start, the compiler runs `rustc --version` as a build child and
//!   compares. An older toolchain, or no `rustc`, gets a warning with the
//!   version found and the version needed. The compiler still starts: it
//!   also builds Python packages, which need no `rustc`.
//! - A Rust build that cargo refuses for this cause fails with a message
//!   that names the toolchain, before the text of cargo.

use std::time::Duration;

use cloacina::packaging::build_child::{ChildPolicy, ChildStep, build_child_command};
use tracing::{info, warn};

/// The oldest `rustc` that builds a Rust package: the `rust-version` of the
/// Cloacina crates of this release.
pub const MIN_RUSTC: &str = env!("CARGO_PKG_RUST_VERSION");

/// How long `rustc --version` may take at start.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the operator does about a toolchain that is too old.
fn how_to_set() -> String {
    format!(
        "The compiler runs the `cargo` and the `rustc` of its PATH. Set RUSTUP_TOOLCHAIN to a \
         toolchain of {MIN_RUSTC} or newer in the environment of the compiler, or change the \
         default toolchain of the machine, and start the compiler again"
    )
}

/// A release of `rustc`: major, minor, patch. A missing patch is 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64, u64);

/// Reads `1.100`, `1.95.0` or `1.96.0-nightly`.
fn parse_version(text: &str) -> Option<Version> {
    let numbers = text.split(['-', '+']).next()?;
    let mut parts = numbers.split('.').map(|part| part.parse::<u64>().ok());
    let major = parts.next()??;
    let minor = parts.next()??;
    let patch = parts.next().unwrap_or(Some(0))?;
    parts
        .next()
        .is_none()
        .then_some(Version(major, minor, patch))
}

/// The version word of `rustc --version`: `1.95.0` of
/// `rustc 1.95.0 (59807616e 2026-04-14)`.
fn version_word(output: &str) -> Option<&str> {
    let mut words = output.split_whitespace();
    (words.next()? == "rustc").then(|| words.next())?
}

/// What the compiler found when it asked for the toolchain of its builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Toolchain {
    /// `rustc` is new enough.
    Ok { found: String },
    /// `rustc` is older than [`MIN_RUSTC`].
    TooOld { found: String },
    /// `rustc` did not run, or its answer has no version.
    Unknown { cause: String },
}

impl Toolchain {
    /// The toolchain from the result of `rustc --version`: its stdout, or the
    /// cause of the failure.
    fn from_probe(probe: Result<String, String>) -> Self {
        let output = match probe {
            Ok(output) => output,
            Err(cause) => return Self::Unknown { cause },
        };
        let needed = parse_version(MIN_RUSTC).expect("the rust-version of this crate is a version");
        match version_word(&output).and_then(|word| Some((word, parse_version(word)?))) {
            Some((word, found)) if found >= needed => Self::Ok {
                found: word.to_string(),
            },
            Some((word, _)) => Self::TooOld {
                found: word.to_string(),
            },
            None => Self::Unknown {
                cause: format!("`rustc --version` gave no version: {}", output.trim()),
            },
        }
    }

    /// The warning of the start, or `None` for a toolchain that is new
    /// enough.
    pub(crate) fn warning(&self) -> Option<String> {
        match self {
            Self::Ok { .. } => None,
            Self::TooOld { found } => Some(format!(
                "the Rust toolchain of this compiler is rustc {found}, and the Cloacina crates \
                 need rustc {MIN_RUSTC} or newer: each build of a Rust package will fail. \
                 Python packages still build. {}",
                how_to_set()
            )),
            Self::Unknown { cause } => Some(format!(
                "the compiler cannot read the version of its Rust toolchain ({cause}). A Rust \
                 package needs rustc {MIN_RUSTC} or newer; Python packages build without it. {}",
                how_to_set()
            )),
        }
    }
}

/// Runs `<rustc> --version` as a build child of `policy`, so that it sees the
/// `PATH` and the `RUSTUP_TOOLCHAIN` that a build sees.
pub(crate) async fn probe(rustc: &str, policy: &ChildPolicy) -> Toolchain {
    let mut cmd =
        tokio::process::Command::from(build_child_command(rustc, policy, ChildStep::Build));
    cmd.arg("--version").kill_on_drop(true);
    let output = match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        }
        Ok(Ok(output)) => Err(format!(
            "`{rustc} --version` ended with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Ok(Err(e)) => Err(format!("`{rustc}` did not start: {e}")),
        Err(_) => Err(format!(
            "`{rustc} --version` gave no answer in {} s",
            PROBE_TIMEOUT.as_secs()
        )),
    };
    Toolchain::from_probe(output)
}

/// Asks for the toolchain of the builds and logs it: a warning when it is
/// too old or not found. It never stops the start.
pub(crate) async fn check_at_start(policy: &ChildPolicy) {
    let toolchain = probe("rustc", policy).await;
    match (&toolchain, toolchain.warning()) {
        (Toolchain::Ok { found }, _) => {
            info!(rustc = %found, needed = MIN_RUSTC, "the Rust toolchain of the builds")
        }
        (_, Some(warning)) => warn!("{warning}"),
        (_, None) => {}
    }
}

/// Turn the cargo error of a `rustc` older than a dependency needs into a
/// message that names the toolchain. It returns `None` when the stderr has
/// no such error.
///
/// Cargo writes `rustc 1.95.0 is not supported by the following packages:`
/// with one `<crate>@<version> requires rustc <version>` line for each
/// crate. An older cargo writes `... requires rustc 1.100 or newer, while
/// the currently active rustc version is 1.95.0`.
pub(crate) fn classify_toolchain_failure(stderr: &str) -> Option<String> {
    let found = if let Some(line) = stderr
        .lines()
        .find(|line| line.contains("is not supported by the following packages"))
    {
        version_word(line.trim_start_matches("error: "))?
    } else {
        let (_, rest) = stderr.split_once("the currently active rustc version is ")?;
        rest.split_whitespace().next()?
    };
    Some(format!(
        "the Rust toolchain of the compiler is too old for this package: it is rustc {found}, \
         and the Cloacina crates of this release need rustc {MIN_RUSTC} or newer. This is a \
         fault of the compiler, not of the package. {}.",
        how_to_set()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina::packaging::build_child::ChildRlimits;

    /// The stderr of a real `cargo build` of a scaffolded Rust package with
    /// `rustc` 1.95.0 (cargo 1.95.0).
    const TOO_OLD_STDERR: &str = "error: rustc 1.95.0 is not supported by the following packages:\n  \
         cloacina-api-types@0.15.0 requires rustc 1.100\n  \
         cloacina-macros@0.15.0 requires rustc 1.100\n  \
         cloacina-workflow@0.15.0 requires rustc 1.100\n\
         Either upgrade rustc or select compatible dependency versions with\n\
         `cargo update <name>@<current-ver> --precise <compatible-ver>`\n\
         where `<compatible-ver>` is the latest version supporting rustc 1.95.0\n";

    fn policy() -> ChildPolicy {
        let rlimits = ChildRlimits {
            cpu_s: 600,
            mem_bytes: 8 * 1024 * 1024 * 1024,
            files: 4096,
            procs: 4096,
        }
        .capped_at_own_limits();
        ChildPolicy::confined(Duration::from_secs(30), rlimits)
    }

    /// A script that stands in for `rustc`: it prints `line` and exits with
    /// `code`.
    #[cfg(unix)]
    fn fake_rustc(dir: &std::path::Path, line: &str, code: i32) -> String {
        let path = dir.join("rustc");
        crate::test_script::write_script(
            &path,
            &format!("#!/bin/sh\necho '{line}'\nexit {code}\n"),
        );
        path.to_string_lossy().to_string()
    }

    #[test]
    fn versions_compare_by_number_and_not_by_text() {
        assert!(parse_version("1.95.0") < parse_version("1.100"));
        assert_eq!(parse_version("1.100"), Some(Version(1, 100, 0)));
        assert_eq!(parse_version("1.100.2"), Some(Version(1, 100, 2)));
        assert_eq!(parse_version("1.101.0-nightly"), Some(Version(1, 101, 0)));
        assert_eq!(parse_version("stable"), None);
        assert_eq!(parse_version("1"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn the_minimum_is_the_rust_version_of_the_workspace() {
        assert!(parse_version(MIN_RUSTC).is_some(), "{MIN_RUSTC}");
    }

    /// The check at start: an old default toolchain gives a warning with the
    /// version found, the version needed and how to set the toolchain.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_old_toolchain_at_start_gives_a_warning_with_both_versions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let rustc = fake_rustc(tmp.path(), "rustc 1.95.0 (59807616e 2026-04-14)", 0);
        let toolchain = probe(&rustc, &policy()).await;
        assert_eq!(
            toolchain,
            Toolchain::TooOld {
                found: "1.95.0".to_string()
            }
        );
        let warning = toolchain.warning().expect("a warning");
        assert!(warning.contains("rustc 1.95.0"), "{warning}");
        assert!(
            warning.contains(&format!("rustc {MIN_RUSTC} or newer")),
            "{warning}"
        );
        assert!(warning.contains("RUSTUP_TOOLCHAIN"), "{warning}");
        assert!(warning.contains("Python packages still build"), "{warning}");
    }

    /// A toolchain at the minimum or above gives no warning.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_toolchain_that_is_new_enough_gives_no_warning() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for version in [format!("{MIN_RUSTC}.0"), "1.250.1".to_string()] {
            let rustc = fake_rustc(
                tmp.path(),
                &format!("rustc {version} (0000000 2026-01-01)"),
                0,
            );
            let toolchain = probe(&rustc, &policy()).await;
            assert_eq!(toolchain, Toolchain::Ok { found: version });
            assert_eq!(toolchain.warning(), None);
        }
    }

    /// No `rustc`, a `rustc` that fails, or an answer with no version: a
    /// warning, and no stop.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_toolchain_that_cannot_be_read_gives_a_warning() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("no-such-rustc");
        let cases = [
            missing.to_string_lossy().to_string(),
            fake_rustc(tmp.path(), "error: toolchain is not installed", 1),
        ];
        for rustc in cases {
            let toolchain = probe(&rustc, &policy()).await;
            assert!(
                matches!(toolchain, Toolchain::Unknown { .. }),
                "{toolchain:?}"
            );
            let warning = toolchain.warning().expect("a warning");
            assert!(
                warning.contains(&format!("rustc {MIN_RUSTC} or newer")),
                "{warning}"
            );
        }
        let odd = Toolchain::from_probe(Ok("something else".to_string()));
        assert!(matches!(odd, Toolchain::Unknown { .. }), "{odd:?}");
    }

    /// The failure of a build for this cause names the toolchain.
    #[test]
    fn a_build_that_cargo_refuses_for_an_old_rustc_names_the_toolchain() {
        let message = classify_toolchain_failure(TOO_OLD_STDERR).expect("should classify");
        assert!(
            message.starts_with("the Rust toolchain of the compiler is too old"),
            "{message}"
        );
        assert!(message.contains("rustc 1.95.0"), "{message}");
        assert!(
            message.contains(&format!("rustc {MIN_RUSTC} or newer")),
            "{message}"
        );
        assert!(message.contains("RUSTUP_TOOLCHAIN"), "{message}");

        let older_cargo = "error: package `cloacina-workflow v0.15.0` cannot be built because it \
             requires rustc 1.100 or newer, while the currently active rustc version is 1.74.1\n";
        let message = classify_toolchain_failure(older_cargo).expect("should classify");
        assert!(message.contains("rustc 1.74.1"), "{message}");
    }

    #[test]
    fn another_build_error_is_not_a_toolchain_failure() {
        let stderr = "error[E0425]: cannot find value `x` in this scope\n\
             error: could not compile `demo` (lib) due to 1 previous error\n";
        assert_eq!(classify_toolchain_failure(stderr), None);
    }
}
