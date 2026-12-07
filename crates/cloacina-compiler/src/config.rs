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

//! Configuration for cloacina-compiler.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use cloacina::UniversalUuid;

/// Kernel-enforced resource ceilings applied to the cargo subprocess via
/// `setrlimit` in a `pre_exec` hook. Linux-only; on other platforms the
/// values are stored but not applied. Closes CLOACI-T-0575 / SEC-06
/// (kernel-bounded resource cost half).
#[derive(Debug, Clone)]
pub struct BuildRlimits {
    /// `RLIMIT_CPU` — CPU-seconds. Note: this is CPU time, not wall-clock;
    /// the wall-clock bound lives in `CompilerConfig::build_timeout`
    /// (CLOACI-T-0573).
    pub cpu_s: u64,
    /// `RLIMIT_AS` — total virtual address space, bytes.
    pub mem_bytes: u64,
    /// `RLIMIT_NOFILE` — max open file descriptors.
    pub files: u64,
    /// `RLIMIT_NPROC` — max user processes (per-uid). Bounds fork bombs.
    pub procs: u64,
}

/// Runtime configuration for the compiler service.
#[derive(Debug, Clone)]
pub struct CompilerConfig {
    pub home: PathBuf,
    pub bind: SocketAddr,
    /// CLOACINA-T-1025: when set, `/metrics` is served only on this address
    /// and `bind` answers 404 for it. `None` keeps `/metrics` on `bind`.
    pub metrics_bind: Option<SocketAddr>,
    pub database_url: String,
    /// CLOACI-T-0779: when set, scope this compiler to a single tenant's Postgres
    /// schema for build isolation (claims/builds only that tenant's packages).
    pub tenant_schema: Option<String>,
    /// CLOACI-T-0780: when set, this is a PER-TARGET compiler. Instead of claiming
    /// pending rows (the primary host path), it scan-and-fills `package_artifacts`
    /// for this triple: success packages lacking its arch are rebuilt from source
    /// (natively — run this in that arch's container) and stored. Value is the
    /// target triple it produces, e.g. "x86_64-linux".
    pub build_target: Option<String>,
    /// CLOACI-T-0780: optional single-package filter for the per-target scan, so an
    /// emulated build stays cheap (build just one package for the alt arch).
    pub build_target_package: Option<String>,
    pub verbose: bool,

    /// How often to poll for new pending rows.
    pub poll_interval: Duration,

    /// Heartbeat update interval while a build is in flight.
    pub heartbeat_interval: Duration,

    /// Threshold past which a stuck `building` row is reset to `pending`.
    /// Must be meaningfully larger than `heartbeat_interval` (spec recommends 6×).
    pub stale_threshold: Duration,

    /// How often the sweeper checks for stale rows.
    pub sweep_interval: Duration,

    /// Cargo flags, e.g. `["build", "--release", "--lib"]`.
    pub cargo_flags: Vec<String>,

    /// Maximum wall-clock time for a single `cargo build`. Builds exceeding
    /// this are SIGKILL'd; the row's heartbeat stops and the stale-build
    /// sweeper resets it back to `pending`. Closes CLOACI-T-0573 / OPS-10
    /// and bounds the wall-clock attack surface for SEC-06.
    pub build_timeout: Duration,

    /// Root directory for unpacking source during builds. Defaults to
    /// `$home/build-tmp` when unset.
    pub tmp_root: Option<PathBuf>,

    /// Shared `CARGO_TARGET_DIR` for per-package builds. When set, every
    /// unpacked package compiles against the same cargo target cache, so
    /// transitive deps (cloacina-workflow, cloacina-macros, …) only compile
    /// once. Falls back to the unpacked dir's default `target/` when unset.
    pub cargo_target_dir: Option<PathBuf>,

    /// Override for the cargo subprocess's `CARGO_HOME`. When `Some`, the
    /// cargo child sees only the registry cache + git checkouts under this
    /// dir. Combined with the `--frozen --offline` defaults, this is how
    /// the operator gates which dependencies a package build can resolve.
    /// `None` leaves `CARGO_HOME` untouched (cargo uses `~/.cargo`).
    /// Operator workflow: `cargo vendor` against a known-good source tree,
    /// point `--vendor-dir` at the resulting cargo home. Closes the
    /// network-side of CLOACI-T-0574 / SEC-06.
    pub vendor_dir: Option<PathBuf>,
    /// DEV ESCAPE HATCH (CLOACI-T-0887): a local cloacina workspace root. When
    /// set, each build injects `[patch.crates-io]` mapping every crate under
    /// `<root>/crates/` to its path — so packages that ship production
    /// crates.io version deps resolve against the UNPUBLISHED local crates
    /// during dev cycles. NOT for production (real packages resolve from
    /// crates.io); only dev/e2e stacks pass `--dev-workspace`.
    pub dev_workspace: Option<PathBuf>,

    /// Kernel-enforced resource ceilings applied via `setrlimit` in a
    /// `pre_exec` hook on Linux. Stored on all platforms but only applied
    /// on Linux (`#[cfg(target_os = "linux")]`). CLOACI-T-0575 / SEC-06.
    pub build_rlimits: BuildRlimits,

    /// Unique identifier for this compiler process. Generated once at
    /// startup and stamped on every `compiler.build.started` /
    /// `compiler.build.finished` audit event so operators can correlate
    /// builds against a specific compiler instance during forensics.
    /// CLOACI-T-0576.
    pub compiler_instance_id: UniversalUuid,

    /// Number of daily-rotated log files to retain on disk. `0` disables
    /// pruning (unbounded). CLOACI-I-0109 / T-0592.
    pub log_retention_days: u64,

    /// How the dependencies of a Python package are vendored from its lock
    /// file: the `uv` program, the Python version, the platforms, and where
    /// the wheels come from (an index, or a wheel folder or a `uv` cache in
    /// the compiler image). CLOACINA-T-1073.
    pub python: crate::python::PythonVendorConfig,

    /// The wall-clock limit of the describe child (`--describe-timeout-s`):
    /// the child that opens a built library, or imports a Python package, to
    /// read its metadata. A describe past the limit is killed and the build
    /// fails with that reason. CLOACINA-T-1074.
    pub describe_timeout: Duration,

    /// The program the describe child runs: the compiler binary. `None` means
    /// this process's own executable. A test, whose own executable is the
    /// test harness, names the built compiler. CLOACINA-T-1074.
    pub describe_program: Option<PathBuf>,

    /// The variables of the build cache sccache that the cargo build child
    /// gets (`--sccache`, CLOACINA-T-1411): `RUSTC_WRAPPER`, `SCCACHE_*` and
    /// the object storage keys. Empty: sccache is off, and the child gets
    /// none of them. See [`sccache_child_env`].
    pub sccache_env: Vec<(String, String)>,
}

/// The variables that a build with sccache passes to the cargo build child,
/// from the compiler's own environment. The child starts with a cleared
/// environment (CLOACI-T-0918), so each one is passed by name.
pub const SCCACHE_CHILD_ENV: &[&str] = &[
    "RUSTC_WRAPPER",
    "SCCACHE_BUCKET",
    "SCCACHE_ENDPOINT",
    "SCCACHE_REGION",
    "SCCACHE_S3_KEY_PREFIX",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
];

/// The variables of [`SCCACHE_CHILD_ENV`] that `lookup` gives, for
/// `--sccache` (CLOACINA-T-1411). `RUSTC_WRAPPER` and `SCCACHE_BUCKET` are
/// required: without them the cache is off or does not work, so the compiler
/// does not start.
pub fn sccache_child_env(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Vec<(String, String)>, String> {
    let env: Vec<(String, String)> = SCCACHE_CHILD_ENV
        .iter()
        .filter_map(|name| {
            lookup(name)
                .filter(|v| !v.trim().is_empty())
                .map(|v| (name.to_string(), v))
        })
        .collect();
    for required in ["RUSTC_WRAPPER", "SCCACHE_BUCKET"] {
        if !env.iter().any(|(k, _)| k == required) {
            return Err(format!(
                "--sccache (CLOACINA_COMPILER_SCCACHE): {required} is not set"
            ));
        }
    }
    Ok(env)
}

/// The default of `--describe-timeout-s`, in seconds.
pub const DEFAULT_DESCRIBE_TIMEOUT_S: u64 = 120;

impl CompilerConfig {
    /// The program of the describe child: `describe_program`, else this
    /// process's own executable.
    pub fn describe_program_or_default(&self) -> Result<PathBuf, String> {
        match &self.describe_program {
            Some(program) => Ok(program.clone()),
            None => std::env::current_exe()
                .map_err(|e| format!("cannot find the compiler's own executable: {e}")),
        }
    }

    /// Resolve the effective tmp-root — uses `$home/build-tmp` when unset.
    pub fn tmp_root_or_default(&self) -> PathBuf {
        self.tmp_root
            .clone()
            .unwrap_or_else(|| self.home.join("build-tmp"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    /// CLOACINA-T-1411: the listed variables that are set, and no other.
    #[test]
    fn the_sccache_env_holds_the_listed_variables_that_are_set() {
        let env = sccache_child_env(lookup(&[
            ("RUSTC_WRAPPER", "sccache"),
            ("SCCACHE_BUCKET", "build-cache"),
            ("SCCACHE_REGION", "eu-west-1"),
            ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
            ("SCCACHE_ENDPOINT", " "),
            ("DATABASE_URL", "postgres://u:p@db/c"),
        ]))
        .unwrap();
        assert_eq!(
            env,
            [
                ("RUSTC_WRAPPER", "sccache"),
                ("SCCACHE_BUCKET", "build-cache"),
                ("SCCACHE_REGION", "eu-west-1"),
                ("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );
    }

    #[test]
    fn the_sccache_env_needs_the_wrapper_and_the_bucket() {
        let err = sccache_child_env(lookup(&[("SCCACHE_BUCKET", "b")])).unwrap_err();
        assert!(err.contains("RUSTC_WRAPPER"), "{err}");
        let err = sccache_child_env(lookup(&[("RUSTC_WRAPPER", "sccache")])).unwrap_err();
        assert!(err.contains("SCCACHE_BUCKET"), "{err}");
    }
}
