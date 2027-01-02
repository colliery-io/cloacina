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

//! The settings of cloacina-compiler.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use cloacina::UniversalUuid;

/// The resource limits that the kernel enforces on each build child. A
/// `pre_exec` hook sets them with `setrlimit`. Linux only: on other
/// platforms, the compiler keeps the values but does not apply them. This
/// closes the kernel-bounded half of CLOACINA-T-0575 / SEC-06.
#[derive(Debug, Clone)]
pub struct BuildRlimits {
    /// `RLIMIT_CPU`, in CPU seconds. This is CPU time, not wall-clock time.
    /// `CompilerConfig::build_timeout` holds the wall-clock limit
    /// (CLOACINA-T-0573).
    pub cpu_s: u64,
    /// The memory limit, in bytes. `RLIMIT_AS`: the total virtual address
    /// space. For the describe step it is `RLIMIT_DATA`: the writable memory
    /// (CLOACINA-T-1625).
    pub mem_bytes: u64,
    /// `RLIMIT_NOFILE`: the maximum number of open file descriptors.
    pub files: u64,
    /// `RLIMIT_NPROC`: the maximum number of processes and threads of the
    /// user. The kernel counts every task of the uid on the host, also those
    /// of other containers (CLOACINA-T-1498). It is a backstop against fork
    /// bombs for the whole uid, not a limit of one build.
    pub procs: u64,
}

impl BuildRlimits {
    /// The limits as the policy of a child process takes them.
    pub(crate) fn of_child(&self) -> cloacina::packaging::build_child::ChildRlimits {
        cloacina::packaging::build_child::ChildRlimits {
            cpu_s: self.cpu_s,
            mem_bytes: self.mem_bytes,
            files: self.files,
            procs: self.procs,
        }
    }
}

/// The default of `--build-rlimit-mem` (CLOACINA-T-1625). The server gives its
/// tenant compilers the same value, and so does the Helm chart. With the old
/// default of `4G`, the `rustc` of the crate `aws-sdk-glue` gets too little
/// address space. The providers for AWS Glue and Iceberg then do not build.
pub const DEFAULT_BUILD_RLIMIT_MEM: &str = "8G";

/// The default of `--build-rlimit-procs` (CLOACINA-T-1498). `RLIMIT_NPROC`
/// counts every task of the uid on the node: the agents, the servers and the
/// other builds that run as uid 10001 count too. With the old default of 256,
/// builds on a busy node failed to start threads. The value is the one of the
/// agent's task workers. The limit of one build is the pids limit of its
/// container: `--pids-limit` on Docker, the kubelet's `podPidsLimit` on
/// Kubernetes.
pub const DEFAULT_BUILD_RLIMIT_PROCS: u64 = 32_768;

/// The runtime settings of the compiler service.
#[derive(Debug, Clone)]
pub struct CompilerConfig {
    pub home: PathBuf,
    pub bind: SocketAddr,
    /// CLOACINA-T-1025: when set, only this address serves `/metrics`, and
    /// `bind` answers 404 for it. `None` keeps `/metrics` on `bind`.
    pub metrics_bind: Option<SocketAddr>,
    pub database_url: String,
    /// CLOACINA-T-0779: when set, this compiler uses only the Postgres schema
    /// of one tenant, for build isolation. It claims and builds only the
    /// packages of that tenant.
    pub tenant_schema: Option<String>,
    /// CLOACINA-T-0780: when set, this is a PER-TARGET compiler. It does not
    /// claim pending rows, as the primary compiler does. It scans and fills
    /// `package_artifacts` for this triple. It builds each successful package
    /// that has no library for its architecture from source, and stores the
    /// library. It builds natively, so run it in a container of that
    /// architecture. The value is the target triple, for example
    /// "x86_64-linux".
    pub build_target: Option<String>,
    /// CLOACINA-T-0780: an optional filter of one package name for the
    /// per-target scan. It keeps an emulated build cheap: the compiler builds
    /// only one package for the other architecture.
    pub build_target_package: Option<String>,
    pub verbose: bool,

    /// How often the compiler polls for new pending rows.
    pub poll_interval: Duration,

    /// How often the compiler updates the heartbeat while a build runs.
    pub heartbeat_interval: Duration,

    /// The age of the heartbeat after which the sweeper sets a stuck
    /// `building` row back to `pending`. It must be much larger than
    /// `heartbeat_interval`. The defaults are 60 seconds and 10 seconds.
    pub stale_threshold: Duration,

    /// How often the sweeper looks for stale rows.
    pub sweep_interval: Duration,

    /// The cargo flags, for example `["build", "--release", "--lib"]`.
    pub cargo_flags: Vec<String>,

    /// The maximum wall-clock time of one `cargo build`. The compiler sends
    /// SIGKILL to a build that runs longer. In the claim loop, the heartbeat
    /// of the row stops, and the stale-build sweeper sets the row back to
    /// `pending`. With `--build-id`, the compiler writes `failed`. This
    /// closes CLOACINA-T-0573 / OPS-10, and limits the wall-clock attack
    /// surface for SEC-06.
    pub build_timeout: Duration,

    /// The root folder where builds unpack the source. When unset, it is
    /// `$home/build-tmp`.
    pub tmp_root: Option<PathBuf>,

    /// A shared `CARGO_TARGET_DIR` for the builds of all packages. When set,
    /// each unpacked package compiles against the same cargo target cache.
    /// So the transitive dependencies (cloacina-workflow, cloacina-macros, …)
    /// compile only once. When unset, each build uses the `target/` folder of
    /// the unpacked package.
    pub cargo_target_dir: Option<PathBuf>,

    /// The `CARGO_HOME` of the build children. When `Some`, the cargo child
    /// sees only the registry cache and git checkouts in this folder. With
    /// the `--frozen --offline` defaults, the operator uses it to control
    /// which dependencies a package build can resolve. `None` does not change
    /// `CARGO_HOME`, so cargo uses `~/.cargo`.
    ///
    /// To make the folder, the operator runs `cargo vendor` against a
    /// known-good source tree. Then the operator points `--vendor-dir` at the
    /// cargo home that it makes. This closes the network half of
    /// CLOACINA-T-0574 / SEC-06.
    pub vendor_dir: Option<PathBuf>,
    /// DEV ESCAPE HATCH (CLOACINA-T-0887): the root of a local cloacina
    /// checkout. When set, each build adds `[patch.crates-io]`, which maps
    /// each crate under `<root>/crates/` to its path. So a package with
    /// crates.io version dependencies builds against the UNPUBLISHED local
    /// crates during development. NOT for production, where packages resolve
    /// from crates.io. Only dev and e2e stacks pass `--dev-workspace`.
    pub dev_workspace: Option<PathBuf>,

    /// The folders of this machine from which a package can use a crate or a
    /// provider by an absolute path (`--allow-local-path`, CLOACINA-T-1728).
    /// The compiler also allows `dev_workspace`. With neither, it refuses each
    /// package that names an absolute path.
    pub allow_local_paths: Vec<PathBuf>,

    /// The resource limits that the kernel enforces, set with `setrlimit` in
    /// a `pre_exec` hook. The compiler keeps them on all platforms, but
    /// applies them only on Linux (`#[cfg(target_os = "linux")]`).
    /// CLOACINA-T-0575 / SEC-06.
    pub build_rlimits: BuildRlimits,

    /// The unique id of this compiler process. The compiler makes it once at
    /// start. Each `compiler.build.started` and `compiler.build.finished`
    /// audit event carries it. So an operator can match builds to one
    /// compiler instance during forensics. CLOACINA-T-0576.
    pub compiler_instance_id: UniversalUuid,

    /// The number of daily log files to keep on disk. `0` turns off pruning,
    /// so the logs have no limit. COLLIERY-I-0108 / CLOACINA-T-0592.
    pub log_retention_days: u64,

    /// How the compiler vendors the dependencies of a Python package from its
    /// lock file. It holds the `uv` program, the Python version and the
    /// platforms. It also holds the wheel source: an index, or a wheel folder
    /// or a `uv` cache in the compiler image. CLOACINA-T-1073.
    pub python: crate::python::PythonVendorConfig,

    /// The wall-clock limit of the describe child (`--describe-timeout-s`).
    /// That child opens a built library, or imports a Python package, to read
    /// its metadata. The compiler kills a describe that runs past the limit,
    /// and the build fails with that reason. CLOACINA-T-1074.
    pub describe_timeout: Duration,

    /// The program that the describe child runs: the compiler binary. `None`
    /// means the executable of this process. A test names the built compiler,
    /// because its own executable is the test harness. CLOACINA-T-1074.
    pub describe_program: Option<PathBuf>,

    /// The variables of the sccache build cache that the cargo build child
    /// gets (`--sccache`, CLOACINA-T-1411): `RUSTC_WRAPPER`, `SCCACHE_*` and
    /// the object storage keys. When empty, sccache is off, and the child
    /// gets none of them. See [`sccache_child_env`].
    pub sccache_env: Vec<(String, String)>,

    /// What the fetch container of the build Job left (CLOACINA-T-1484). Set
    /// on a build that runs after one: the build then fetches nothing from
    /// the network. `None`: the build fetches for itself.
    pub fetched: Option<crate::sources::Handoff>,

    /// The key that this compiler signs its builds with (CLOACINA-T-1779).
    pub builder_key: BuilderKeySource,

    /// Who can sign a package that this compiler builds (CLOACINA-T-1781).
    pub authors: AuthorSource,
}

/// Where the builder key of a compiler comes from.
#[derive(Debug, Clone, Default)]
pub enum BuilderKeySource {
    /// No setting. A compiler that runs all the time keeps its own key in its
    /// home folder. A build Job has no key.
    #[default]
    Unset,
    /// The key from `CLOACINA_BUILDER_KEY` or from the key file.
    Given(Box<cloacina::security::BuilderKey>),
    /// The key file is empty: the server that wrote it has no key for the
    /// tenant.
    NoKey,
}

/// Where the keys of the authors come from.
#[derive(Debug, Clone)]
pub enum AuthorSource {
    /// The trusted keys in the database, read again for each check.
    Database(cloacina::security::SecurityConfig),
    /// The keys that the server gave to a build Job.
    Given(cloacina::security::AuthorTrust),
}

impl Default for AuthorSource {
    fn default() -> Self {
        Self::Database(Default::default())
    }
}

/// The variables that a build with sccache passes from the compiler
/// environment to the cargo build child. The child starts with a cleared
/// environment (CLOACINA-T-0918), so the compiler passes each one by name.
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
/// `--sccache` (CLOACINA-T-1411). It skips a variable with an empty value.
/// `RUSTC_WRAPPER` and `SCCACHE_BUCKET` must have a value. Without them, the
/// cache is off or does not work, so it returns an error and the compiler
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
    /// The program of the describe child: `describe_program`, else the
    /// executable of this process.
    pub fn describe_program_or_default(&self) -> Result<PathBuf, String> {
        match &self.describe_program {
            Some(program) => Ok(program.clone()),
            None => std::env::current_exe()
                .map_err(|e| format!("cannot find the compiler's own executable: {e}")),
        }
    }

    /// The folders that a package can name by an absolute path. These are
    /// `allow_local_paths` and `dev_workspace`: the builds of a dev stack use
    /// the crates of that checkout in any case.
    pub(crate) fn local_paths(&self) -> Vec<PathBuf> {
        self.allow_local_paths
            .iter()
            .chain(&self.dev_workspace)
            .cloned()
            .collect()
    }

    /// The tmp root that the builds use: `tmp_root`, else `$home/build-tmp`.
    pub fn tmp_root_or_default(&self) -> PathBuf {
        self.tmp_root
            .clone()
            .unwrap_or_else(|| self.home.join("build-tmp"))
    }

    /// These settings for a build that runs after the fetch container
    /// (CLOACINA-T-1484). cargo fetches offline, from the cargo home the
    /// fetch filled. `uv` reads the index URL of the fetch, without its
    /// login. With a `uv` cache and no wheel folder, it vendors offline from
    /// the cache the fetch filled.
    pub fn with_handoff(&self, handoff: crate::sources::Handoff) -> Self {
        let mut config = self.clone();
        let source = &mut config.python.source;
        source.index_url = handoff.python_index_url.clone();
        if source.wheel_dir.is_none() && source.cache_dir.is_some() {
            source.offline = true;
        }
        config.fetched = Some(handoff);
        config
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A config with the folder `home`, for a test that starts no build.
    pub(crate) fn config(home: &std::path::Path) -> CompilerConfig {
        CompilerConfig {
            home: home.to_path_buf(),
            bind: "127.0.0.1:0".parse().unwrap(),
            metrics_bind: None,
            database_url: String::new(),
            tenant_schema: None,
            build_target: None,
            build_target_package: None,
            verbose: false,
            poll_interval: Duration::from_secs(1),
            heartbeat_interval: Duration::from_secs(1),
            stale_threshold: Duration::from_secs(1),
            sweep_interval: Duration::from_secs(1),
            cargo_flags: Vec::new(),
            build_timeout: Duration::from_secs(1),
            tmp_root: None,
            cargo_target_dir: None,
            vendor_dir: None,
            dev_workspace: None,
            allow_local_paths: Vec::new(),
            build_rlimits: BuildRlimits {
                cpu_s: 1,
                mem_bytes: 1,
                files: 1,
                procs: 1,
            },
            compiler_instance_id: UniversalUuid::new_v4(),
            log_retention_days: 0,
            python: Default::default(),
            describe_timeout: Duration::from_secs(1),
            describe_program: None,
            sccache_env: Vec::new(),
            fetched: None,
            builder_key: Default::default(),
            authors: Default::default(),
        }
    }

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    /// CLOACINA-T-1411: the result holds the listed variables that have a
    /// value, and no other.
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

    /// CLOACINA-T-1484: after the fetch container, `uv` reads the index of
    /// the fetch without its login. With a cache and no wheel folder, it
    /// reads offline from the cache.
    #[test]
    fn the_handoff_sets_the_python_index_and_offline_from_the_cache() {
        use crate::sources::Handoff;
        let handoff = Handoff {
            python_index_url: Some("https://pypi.example.com/simple".to_string()),
            ..Handoff::default()
        };
        let mut config = config(std::path::Path::new("/tmp/cloacina"));
        let after = config.with_handoff(handoff.clone());
        assert_eq!(
            after.python.source.index_url.as_deref(),
            Some("https://pypi.example.com/simple")
        );
        // No cache: nothing to read offline.
        assert!(!after.python.source.offline);
        assert_eq!(after.fetched, Some(handoff.clone()));

        config.python.source.cache_dir = Some(PathBuf::from("/var/cloacina/cache/uv"));
        assert!(config.with_handoff(handoff.clone()).python.source.offline);

        // A wheel folder: `uv` reads it and the index, as the settings say.
        config.python.source.wheel_dir = Some(PathBuf::from("/opt/wheels"));
        assert!(!config.with_handoff(handoff).python.source.offline);
    }

    #[test]
    fn the_sccache_env_needs_the_wrapper_and_the_bucket() {
        let err = sccache_child_env(lookup(&[("SCCACHE_BUCKET", "b")])).unwrap_err();
        assert!(err.contains("RUSTC_WRAPPER"), "{err}");
        let err = sccache_child_env(lookup(&[("RUSTC_WRAPPER", "sccache")])).unwrap_err();
        assert!(err.contains("SCCACHE_BUCKET"), "{err}");
    }
}
