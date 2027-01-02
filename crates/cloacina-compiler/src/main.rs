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

//! cloacina-compiler: the build service for Cloacina packages.
//!
//! It polls the database for packages with `build_status = pending` and
//! compiles them. It writes the cdylib bytes to
//! `workflow_packages.compiled_data`. The reconcilers of `cloacina-server`
//! and `cloacinactl daemon` then load the bytes. They need no Rust toolchain.
//! See COLLIERY-I-0096 and ADR-0004.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;

use cloacina_compiler::{
    BuildRlimits, CompilerConfig, DEFAULT_BUILD_RLIMIT_MEM, DEFAULT_BUILD_RLIMIT_PROCS, FetchOnly,
    OneShot, PythonVendorConfig, WheelSource, run, run_one_shot,
};

/// cloacina-compiler — DB-queue-driven build service.
#[derive(Parser)]
#[command(name = "cloacina-compiler")]
#[command(author, version, about, long_about = None)]
// CLOACINA-T-1496: the fetch flags go with either one-shot mode.
#[command(group(clap::ArgGroup::new("one_shot_mode").args(["build_id", "maintenance"])))]
struct Cli {
    /// Enable verbose logging
    #[arg(short, long)]
    verbose: bool,

    /// Cloacina home directory (logs + tmp scratch space). The images set it
    /// with `CLOACINA_HOME`.
    #[arg(long, env = "CLOACINA_HOME", default_value_os_t = default_home())]
    home: PathBuf,

    /// Address to bind the local /health + /v1/status endpoint to.
    #[arg(long, default_value = "127.0.0.1:9000")]
    bind: SocketAddr,

    /// Address of a separate listener for `/metrics`. When set, `/metrics` is
    /// served only there and `--bind` answers 404 for it. When not set,
    /// `/metrics` stays on `--bind`.
    #[arg(long, env = "CLOACINA_COMPILER_METRICS_BIND")]
    metrics_bind: Option<SocketAddr>,

    /// Database URL. The flag wins over the DATABASE_URL env var.
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,

    /// Scope this compiler to a single tenant's Postgres schema for build
    /// ISOLATION. When set, the compiler claims and builds ONLY that tenant's
    /// pending packages (separate source, logs, and target dir per tenant — no
    /// cross-tenant leakage). Omit for the default (public) schema. Run one
    /// compiler per tenant, mirroring the tenant-scoped agent fleet.
    #[arg(long, env = "CLOACINA_TENANT_SCHEMA")]
    tenant_schema: Option<String>,

    /// Run as a PER-TARGET compiler producing cdylibs for this triple (e.g.
    /// "x86_64-linux"). Scan-and-fills `package_artifacts` for success packages
    /// lacking this arch, building natively — run the container on that arch
    /// (e.g. docker `platform: linux/amd64`). Omit for the primary host
    /// compiler (which claims pending rows into `workflow_packages`).
    #[arg(long, env = "CLOACINA_BUILD_TARGET")]
    build_target: Option<String>,

    /// Build one package row and end: a build Job or a build container runs
    /// the compiler in this mode. The server sets the row to `building`
    /// before it starts the compiler. The compiler builds the row and writes
    /// `success` or `failed`. A build past `--build-timeout-s` is written
    /// `failed`. A row that is not `building` is not changed. The exit code is
    /// 3 when the row ends `failed`, so the build Job fails. It is 0 when the
    /// row ends `success` or there is nothing to do, and 1 when the row cannot
    /// be read or written. No health listener and no metrics listener start.
    #[arg(
        long,
        value_name = "PACKAGE_ID",
        conflicts_with_all = ["maintenance", "build_target"]
    )]
    build_id: Option<uuid::Uuid>,

    /// Run the describe pass and the interface pass until both find no
    /// package, then end. The exit code is 0 when the passes are done, and 1
    /// when the database cannot be read or written. No health listener and no
    /// metrics listener start.
    #[arg(long, conflicts_with_all = ["build_id", "build_target"])]
    maintenance: bool,

    /// With `--build-id` or `--maintenance`: run only the fetch step and end.
    /// This is the first container of a build Job (CLOACINA-T-1484). It reads
    /// the package sources (`--package-sources`), downloads the crates and
    /// the Python wheels, and writes a hand-off to `--fetch-dir` for the
    /// build container. No code of the package runs. A failed fetch writes
    /// `failed` on the row and ends with exit 3. Needs `--fetch-dir` and
    /// `--fetch-private-dir`.
    ///
    /// With `--maintenance` (CLOACINA-T-1496), it fetches the crates of each
    /// Rust package that the interface pass may rebuild. A failed fetch of one
    /// package goes into the hand-off, and the fetch goes on with the others.
    /// When it cannot read the package sources, it fetches for no package and
    /// the hand-off says why (CLOACINA-T-1499).
    #[arg(
        long,
        requires_all = ["one_shot_mode", "fetch_dir", "fetch_private_dir"]
    )]
    fetch_only: bool,

    /// With `--build-id` or `--maintenance`: the folder that the fetch
    /// container and the build container share (CLOACINA-T-1484). With
    /// `--fetch-only`, the fetch writes its hand-off there. Without it, the
    /// build reads the hand-off and fetches nothing from the network.
    #[arg(long, value_name = "DIR", requires = "one_shot_mode")]
    fetch_dir: Option<PathBuf>,

    /// With `--fetch-only`: a folder that holds a package sources Secret.
    /// Repeat it. The fetch reads the first folder that holds files, so give
    /// the operator's Secret first (CLOACINA-T-1484).
    #[arg(long, value_name = "DIR", requires = "fetch_only")]
    package_sources: Vec<PathBuf>,

    /// With `--fetch-only`: a folder that only the fetch container mounts.
    /// The git, SSH and cargo files with credentials go there
    /// (CLOACINA-T-1484).
    #[arg(long, value_name = "DIR", requires = "fetch_only")]
    fetch_private_dir: Option<PathBuf>,

    /// Restrict the per-target scan to one package name (keeps an emulated
    /// build cheap). Only meaningful with --build-target.
    #[arg(long, env = "CLOACINA_BUILD_TARGET_PACKAGE")]
    build_target_package: Option<String>,

    /// Poll interval for new pending rows (milliseconds).
    #[arg(long, default_value_t = 2000)]
    poll_interval_ms: u64,

    /// Heartbeat interval while building (seconds).
    #[arg(long, default_value_t = 10)]
    heartbeat_interval_s: u64,

    /// Threshold past which a stuck `building` row is reset to `pending`
    /// (seconds). Should be at least 3× heartbeat interval.
    #[arg(long, default_value_t = 60)]
    stale_threshold_s: u64,

    /// Sweeper loop interval (seconds).
    #[arg(long, default_value_t = 30)]
    sweep_interval_s: u64,

    /// Extra cargo build flags APPENDED to the default list (`build --release
    /// --lib --frozen --offline`). Repeatable. Appending keeps the `--frozen
    /// --offline` posture intact; to replace the whole list — e.g. to
    /// deliberately drop the offline posture — use `--cargo-flags-replace`.
    /// The build always adds `--features packaged`.
    #[arg(long = "cargo-flag", allow_hyphen_values = true)]
    cargo_flags: Vec<String>,

    /// FULL OVERRIDE: replace the entire cargo flag list, defaults included.
    /// Repeatable; the list you supply must start with the cargo subcommand
    /// (usually `build`). Dropping `--frozen --offline` this way re-enables
    /// network access during the compile phase — that is the point of making it
    /// an explicit escape hatch. Example: `--cargo-flags-replace build
    /// --cargo-flags-replace --lib --cargo-flags-replace --locked`. Conflicts
    /// with `--cargo-flag`. With
    /// `--locked` in the list, the fetch keeps the `Cargo.lock` of a package
    /// too, and a lock that does not agree with `Cargo.toml` fails the build.
    #[arg(
        long = "cargo-flags-replace",
        conflicts_with = "cargo_flags",
        allow_hyphen_values = true
    )]
    cargo_flags_replace: Vec<String>,

    /// Shared CARGO_TARGET_DIR for per-package builds. When set, transitive
    /// deps are compiled once and reused across packages — critical for
    /// dev / CI where many small packages get uploaded. Defaults to the
    /// unpacked package's own `target/` when unset.
    #[arg(long)]
    cargo_target_dir: Option<PathBuf>,

    /// Maximum wall-clock time for a single cargo build (seconds). Builds
    /// exceeding this are killed (SIGKILL). The claim loop leaves the row for
    /// the stale-build sweeper to reset; `--build-id` writes it `failed`.
    /// Default 600s (10 min).
    #[arg(long, env = "CLOACINA_COMPILER_BUILD_TIMEOUT_S", default_value_t = 600)]
    build_timeout_s: u64,

    /// Maximum wall-clock time of the describe step (seconds): the child
    /// process that opens a built library, or imports a Python package, to read
    /// its metadata. A describe past the limit is killed and the build fails
    /// with that reason. Default 120.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_DESCRIBE_TIMEOUT_S",
        default_value_t = cloacina_compiler::DEFAULT_DESCRIBE_TIMEOUT_S
    )]
    describe_timeout_s: u64,

    /// Override `CARGO_HOME` for the cargo subprocess. Operator-managed: run
    /// `cargo vendor` against a known-good source tree, point this at the
    /// resulting cargo home. The compiler combines this with `--frozen
    /// --offline` so package builds resolve only what the operator has
    /// explicitly allowed. Unset means cargo uses its usual `~/.cargo`.
    #[arg(long, env = "CLOACINA_COMPILER_VENDOR_DIR")]
    vendor_dir: Option<PathBuf>,

    /// DEV ESCAPE HATCH: local cloacina workspace root. When set, each build
    /// injects `[patch.crates-io]` mapping `<root>/crates/*` to their paths, so
    /// packages that ship crates.io version deps resolve against the
    /// UNPUBLISHED local crates during dev cycles. NOT for production; only
    /// dev/e2e stacks (e.g. the demo compiler) set this.
    #[arg(long, env = "CLOACINA_COMPILER_DEV_WORKSPACE")]
    dev_workspace: Option<PathBuf>,

    /// A folder of this machine from which a package can use a provider or a
    /// crate by an absolute path. Repeat it, or give a comma-separated list.
    /// Default: none, and the compiler refuses a package that names an absolute
    /// path. The check follows symbolic links. The text of a file in the folder
    /// can be in the build error that the author of a package reads. The
    /// compiler allows the folder of `--dev-workspace` too.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_ALLOW_LOCAL_PATH",
        value_name = "DIR",
        value_delimiter = ','
    )]
    allow_local_path: Vec<PathBuf>,

    /// `RLIMIT_CPU` (CPU-seconds) for the cargo subprocess. Linux-only. Default
    /// matches `--build-timeout-s` as a generous upper bound; the wall-clock
    /// timeout is the real bound.
    #[arg(long, env = "CLOACINA_COMPILER_BUILD_RLIMIT_CPU")]
    build_rlimit_cpu: Option<u64>,

    /// The memory limit of each process of a build: `RLIMIT_AS` (virtual
    /// address space). For the describe step it is `RLIMIT_DATA` (writable
    /// memory). Linux-only. Accepts plain bytes or human-readable suffixes
    /// (`K`, `M`, `G`). Default 8 GiB.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_BUILD_RLIMIT_MEM",
        default_value = DEFAULT_BUILD_RLIMIT_MEM,
        value_parser = parse_size
    )]
    build_rlimit_mem: u64,

    /// `RLIMIT_NOFILE` (max open fds) for the cargo subprocess. Linux-only.
    /// Default 1024.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_BUILD_RLIMIT_FILES",
        default_value_t = 1024
    )]
    build_rlimit_files: u64,

    /// `RLIMIT_NPROC` for the cargo subprocess. Linux-only. The kernel counts
    /// every process and thread of the uid on the host, also those of other
    /// containers. It is a backstop for the uid, not a limit of one build.
    /// Default 32768.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_BUILD_RLIMIT_PROCS",
        default_value_t = DEFAULT_BUILD_RLIMIT_PROCS
    )]
    build_rlimit_procs: u64,

    /// Number of daily-rotated log files to retain on disk. `0` disables
    /// pruning entirely (unbounded — explicit opt-out). Default 14 days.
    #[arg(long, default_value_t = 14)]
    log_retention_days: u64,

    /// The largest size, in bytes, that a package archive may unpack to. The
    /// compiler refuses to build a package that unpacks to more. Default:
    /// 524288000 (500 MiB). The limits of 10,000 entries and of 10 times the
    /// archive size stay.
    #[arg(
        long,
        env = "CLOACINA_MAX_UNPACKED_BYTES",
        default_value_t = cloacina_workflow_plugin::unpack_limit::DEFAULT_MAX_UNPACKED_BYTES
    )]
    max_unpacked_bytes: u64,

    /// Python packages: a platform to vendor dependencies for, as
    /// `<arch>-<os>`. Repeat it, or give a comma-separated list. Default: the
    /// two platforms of the official agent image, `aarch64-linux` and
    /// `x86_64-linux`. A server or an agent on another platform gets no
    /// dependencies for a package that the compiler vendored.
    #[arg(
        long = "python-platform",
        env = "CLOACINA_COMPILER_PYTHON_PLATFORMS",
        value_name = "ARCH-OS",
        value_delimiter = ','
    )]
    python_platform: Vec<String>,

    /// Python packages: the Python version to vendor dependencies for, as
    /// `major.minor`. It must be the Python of the servers and agents. Default
    /// 3.11, the Python of the official images.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_PYTHON_VERSION",
        value_name = "MAJOR.MINOR",
        default_value = "3.11"
    )]
    python_version: String,

    /// Python packages: the package index that wheels are downloaded from.
    /// Default: PyPI. Not used with `--python-offline` and a wheel folder. Set
    /// it through the environment when the URL holds a password.
    #[arg(long, env = "CLOACINA_COMPILER_PYTHON_INDEX_URL", value_name = "URL")]
    python_index_url: Option<String>,

    /// Python packages: a folder of wheel files, for example one baked into the
    /// compiler image. It is one more place to find wheels, next to the index;
    /// the index is still read. With `--python-offline` it is the only source.
    #[arg(long, env = "CLOACINA_COMPILER_PYTHON_WHEEL_DIR", value_name = "DIR")]
    python_wheel_dir: Option<PathBuf>,

    /// Python packages: the cache folder of `uv`. Default: `uv`'s own, under
    /// the home folder. The compiler's user must be able to write to it.
    #[arg(
        long,
        env = "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR",
        value_name = "DIR"
    )]
    python_uv_cache_dir: Option<PathBuf>,

    /// Python packages: vendor with no network. Every wheel must be in the
    /// wheel folder (`--python-wheel-dir`), or else in the `uv` cache
    /// (`--python-uv-cache-dir`). A build that needs a wheel that is not there
    /// fails and names it.
    #[arg(long, env = "CLOACINA_COMPILER_PYTHON_OFFLINE")]
    python_offline: bool,

    /// Give the cargo build the variables of the build cache sccache from
    /// this process's environment: `RUSTC_WRAPPER`, `SCCACHE_BUCKET`,
    /// `SCCACHE_ENDPOINT`, `SCCACHE_REGION`, `SCCACHE_S3_KEY_PREFIX`,
    /// `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Without this flag the
    /// cargo build gets none of them. `RUSTC_WRAPPER` and `SCCACHE_BUCKET`
    /// must be set. The build code of a package can read the keys.
    #[arg(long, env = "CLOACINA_COMPILER_SCCACHE")]
    sccache: bool,

    /// Python packages: the `uv` program. Default: `uv` on `PATH`.
    #[arg(long, env = "CLOACINA_UV", value_name = "PATH", default_value = "uv")]
    uv: PathBuf,

    /// A PEM file of CA certificates that the outbound HTTPS calls
    /// (`wasi:http`) of WASM plugins trust in addition to the public roots.
    /// The describe step loads the providers a Python package declares; it
    /// gets the file too. The file is read once at start; a file that is
    /// missing, empty or holds a certificate that is not valid stops the
    /// start. It grants no egress.
    #[arg(long, env = "CLOACINA_EXTRA_CA_BUNDLE", value_name = "PATH")]
    extra_ca_bundle: Option<PathBuf>,

    /// Build only packages with the signature of a trusted author, and sign
    /// each build. Give the compiler the same value as the server. The compiler
    /// does not start with this flag when it has no builder key. It always
    /// checks a signature that is there. A build that the server starts gets
    /// this setting from the server.
    #[arg(long, env = "CLOACINA_REQUIRE_SIGNATURES")]
    require_signatures: bool,

    /// The verification org of the server: the trusted keys of this owner count
    /// for the packages of each tenant. Give the compiler the same value as the
    /// server.
    #[arg(long, env = "CLOACINA_VERIFICATION_ORG_ID", value_name = "UUID")]
    verification_org_id: Option<uuid::Uuid>,

    /// A file with the builder key of the tenant, as `cloacina-server
    /// builder-key export` writes it. An empty file means that the server has no
    /// key: the builds then have no signature. `CLOACINA_BUILDER_KEY` wins over
    /// the file. With neither, the compiler keeps its own key in its home folder.
    #[arg(long, env = "CLOACINA_BUILDER_KEY_FILE", value_name = "PATH")]
    builder_key_file: Option<PathBuf>,
}

/// Parse a byte size with an optional `K`, `M` or `G` suffix (base 1024).
/// Examples: `4096`, `512K`, `4G`. The suffix can be upper or lower case.
fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty size".to_string());
    }
    let (num_str, multiplier) = match s.chars().last().unwrap() {
        c if c.is_ascii_digit() => (s, 1u64),
        'K' | 'k' => (&s[..s.len() - 1], 1024u64),
        'M' | 'm' => (&s[..s.len() - 1], 1024 * 1024),
        'G' | 'g' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        other => return Err(format!("unrecognized size suffix '{other}'")),
    };
    let n: u64 = num_str
        .trim()
        .parse()
        .map_err(|e: std::num::ParseIntError| format!("invalid number '{num_str}': {e}"))?;
    n.checked_mul(multiplier)
        .ok_or_else(|| format!("size '{s}' overflows u64"))
}

/// The home folder of the user. This function replaces the `dirs` crate
/// (CLOACINA-T-0942): the compiler used that crate only to find the home folder.
fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let var = "USERPROFILE";
    #[cfg(not(windows))]
    let var = "HOME";
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn default_home() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cloacina")
}

fn main() -> Result<std::process::ExitCode> {
    // CLOACINA-T-1074: describe mode. The compiler starts this same binary as
    // a child to read a built package's metadata. Checked before the service
    // arguments are parsed: the child gets no database URL.
    let mut args = std::env::args_os();
    let _program = args.next();
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new(cloacina_compiler::DESCRIBE_MODE)) {
        let code = cloacina_compiler::run_describe_child(args.collect());
        // Leave at once: the package's code may have started threads.
        std::process::exit(code);
    }
    // `cloacina-compiler emit-flags`: print the flag reference as JSON and
    // exit. It needs no database URL. `angreal docs flags` writes the
    // reference pages of the docs from it.
    if first.as_deref() == Some(std::ffi::OsStr::new(cloacina::flag_reference::EMIT_FLAGS)) {
        use clap::CommandFactory as _;
        cloacina::flag_reference::print_flag_reference(&Cli::command());
        return Ok(std::process::ExitCode::SUCCESS);
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve())
}

async fn serve() -> Result<std::process::ExitCode> {
    let cli = Cli::parse();
    cloacina_workflow_plugin::unpack_limit::set_max_unpacked_bytes(cli.max_unpacked_bytes)
        .map_err(|e| anyhow::anyhow!(e))?;
    // CLOACINA-T-1398: the extra CA bundle of WASM plugins. A bundle that
    // cannot be used stops the start; the describe child gets its path.
    cloacina_compiler::install_extra_ca_bundle(cli.extra_ca_bundle.as_deref())
        .map_err(|e| anyhow::anyhow!("--extra-ca-bundle / CLOACINA_EXTRA_CA_BUNDLE: {e}"))?;

    // Default flags include `--frozen --offline` so package builds resolve
    // only against the operator's vendor dir (CLOACINA-T-0574 / SEC-06).
    // `--cargo-flag` APPENDS to the defaults — a stray extra flag must not
    // silently drop the offline posture (CLOACINA-T-0918). The explicit
    // `--cargo-flags-replace` escape hatch replaces the whole list.
    let cargo_flags = if !cli.cargo_flags_replace.is_empty() {
        cli.cargo_flags_replace
    } else {
        let mut flags = vec![
            "build".to_string(),
            "--release".to_string(),
            "--lib".to_string(),
            "--frozen".to_string(),
            "--offline".to_string(),
        ];
        flags.extend(cli.cargo_flags);
        flags
    };

    if cli.build_timeout_s == 0 {
        anyhow::bail!("--build-timeout-s must be greater than zero");
    }
    if cli.describe_timeout_s == 0 {
        anyhow::bail!("--describe-timeout-s must be greater than zero");
    }

    // CLOACINA-T-1728: an empty variable gives one empty path.
    let mut allow_local_paths = cli.allow_local_path;
    allow_local_paths.retain(|folder| !folder.as_os_str().is_empty());
    if let Some(folder) = allow_local_paths
        .iter()
        .find(|folder| !folder.is_absolute())
    {
        anyhow::bail!(
            "{}: '{}' is not an absolute path",
            cloacina_workflow_plugin::package_paths::ALLOW_LOCAL_PATH,
            folder.display()
        );
    }

    // CLOACINA-T-1073: a setting that cannot work stops the compiler at start.
    let python_defaults = PythonVendorConfig::default();
    let python = PythonVendorConfig {
        uv: cli.uv,
        python_version: cli.python_version,
        platforms: if cli.python_platform.is_empty() {
            python_defaults.platforms
        } else {
            cli.python_platform
        },
        source: WheelSource {
            index_url: cli.python_index_url.filter(|u| !u.trim().is_empty()),
            wheel_dir: cli.python_wheel_dir,
            cache_dir: cli.python_uv_cache_dir,
            offline: cli.python_offline,
        },
    }
    .checked()
    .map_err(|e| anyhow::anyhow!(e))?;

    // CLOACINA-T-1411: the build cache sccache.
    let sccache_env = if cli.sccache {
        cloacina_compiler::sccache_child_env(|k| std::env::var(k).ok())
            .map_err(|e| anyhow::anyhow!(e))?
    } else {
        Vec::new()
    };

    // CLOACINA-T-1408: the one-shot modes of a build Job.
    // CLOACINA-T-1484: the fetch container and the build container after it.
    // CLOACINA-T-1496: a maintenance build has the two containers too.
    let fetch_only = |fetch_dir: PathBuf| -> Result<FetchOnly> {
        Ok(FetchOnly {
            sources: cli.package_sources,
            private_dir: cli
                .fetch_private_dir
                .ok_or_else(|| anyhow::anyhow!("--fetch-only needs --fetch-private-dir"))?,
            fetch_dir,
        })
    };
    let one_shot = match (cli.build_id, cli.maintenance) {
        (Some(id), _) => Some(match (cli.fetch_only, cli.fetch_dir) {
            (true, Some(fetch_dir)) => OneShot::Fetch(id, fetch_only(fetch_dir)?),
            (false, Some(fetch_dir)) => OneShot::BuildFetched(id, fetch_dir),
            (_, None) => OneShot::BuildId(id),
        }),
        (None, true) => Some(match (cli.fetch_only, cli.fetch_dir) {
            (true, Some(fetch_dir)) => OneShot::MaintenanceFetch(fetch_only(fetch_dir)?),
            (false, Some(fetch_dir)) => OneShot::MaintenanceFetched(fetch_dir),
            (_, None) => OneShot::Maintenance,
        }),
        (None, false) => None,
    };

    let config = CompilerConfig {
        home: cli.home,
        bind: cli.bind,
        metrics_bind: cli.metrics_bind,
        database_url: cli.database_url,
        tenant_schema: cli.tenant_schema,
        build_target: cli.build_target,
        build_target_package: cli.build_target_package,
        verbose: cli.verbose,
        poll_interval: Duration::from_millis(cli.poll_interval_ms),
        heartbeat_interval: Duration::from_secs(cli.heartbeat_interval_s),
        stale_threshold: Duration::from_secs(cli.stale_threshold_s),
        sweep_interval: Duration::from_secs(cli.sweep_interval_s),
        cargo_flags,
        tmp_root: None,
        cargo_target_dir: cli.cargo_target_dir,
        build_timeout: Duration::from_secs(cli.build_timeout_s),
        vendor_dir: cli.vendor_dir,
        dev_workspace: cli.dev_workspace,
        allow_local_paths,
        build_rlimits: BuildRlimits {
            // RLIMIT_CPU default tracks the wall-clock timeout: CLOACINA-T-0573 is
            // the real bound; this is a generous upper ceiling.
            cpu_s: cli.build_rlimit_cpu.unwrap_or(cli.build_timeout_s),
            mem_bytes: cli.build_rlimit_mem,
            files: cli.build_rlimit_files,
            procs: cli.build_rlimit_procs,
        },
        // CLOACINA-T-0576: stamp every compiler.build.* audit event with a
        // process-unique id so operators can correlate builds back to a
        // specific compiler instance (e.g. when chasing flake or kill
        // events across a worker pool).
        compiler_instance_id: cloacina::UniversalUuid::new_v4(),
        log_retention_days: cli.log_retention_days,
        python,
        describe_timeout: Duration::from_secs(cli.describe_timeout_s),
        // The describe child is this binary.
        describe_program: None,
        sccache_env,
        fetched: None,
        builder_key: cloacina_compiler::given_builder_key(cli.builder_key_file.as_deref())?,
        authors: cloacina_compiler::author_source(cloacina::security::SecurityConfig {
            require_signatures: cli.require_signatures,
            verification_org_id: cli.verification_org_id.map(cloacina::UniversalUuid),
            ..Default::default()
        })?,
    };

    match one_shot {
        Some(mode) => run_one_shot(config, mode)
            .await
            .map(std::process::ExitCode::from),
        None => run(config).await.map(|()| std::process::ExitCode::SUCCESS),
    }
}

// ---------------------------------------------------------------------------
// CLOACINA-T-0575: byte-suffix parser for --build-rlimit-mem
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::{Cli, parse_size};
    use clap::Parser;
    use std::path::PathBuf;

    /// CLOACINA-T-1088: `CLOACINA_HOME` sets the home, and `--home` wins over
    /// it. It is one test, so that no other test of this binary sets the
    /// variable at the same time.
    #[test]
    fn cloacina_home_env_sets_the_home_and_the_flag_wins() {
        // SAFETY: no other test in this binary reads or writes the process
        // environment.
        unsafe { std::env::set_var("CLOACINA_HOME", "/var/lib/cloacina") };
        let from_env =
            Cli::try_parse_from(["cloacina-compiler", "--database-url", "postgres://h/d"]).unwrap();
        let from_flag = Cli::try_parse_from([
            "cloacina-compiler",
            "--database-url",
            "postgres://h/d",
            "--home",
            "/srv/cloacina",
        ])
        .unwrap();
        unsafe { std::env::remove_var("CLOACINA_HOME") };
        assert_eq!(from_env.home, PathBuf::from("/var/lib/cloacina"));
        assert_eq!(from_flag.home, PathBuf::from("/srv/cloacina"));
    }

    /// CLOACINA-T-1625: the compiler, the Helm chart and the released compose
    /// file state one memory limit.
    #[test]
    fn the_default_memory_limit_is_the_one_of_the_chart_and_the_compose_file() {
        let cli =
            Cli::try_parse_from(["cloacina-compiler", "--database-url", "postgres://h/d"]).unwrap();
        assert_eq!(cli.build_rlimit_mem, 8 * 1024 * 1024 * 1024);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        let default = super::DEFAULT_BUILD_RLIMIT_MEM;
        let chart = read("charts/cloacina-server/values.yaml");
        assert!(chart.contains(&format!("    buildRlimitMem: {default}\n")));
        let compose = read("deploy/docker-compose/cloacina.yml");
        assert!(compose.contains(&format!(
            "- \"--build-rlimit-mem\"\n      - \"{default}\"\n"
        )));
    }

    /// CLOACINA-T-1612: a cargo flag that starts with `--` is a value of
    /// `--cargo-flags-replace` and of `--cargo-flag`, as a separate argument.
    #[test]
    fn a_cargo_flag_value_can_start_with_a_hyphen() {
        let db = ["--database-url", "postgres://h/d"];
        let cli = Cli::try_parse_from([
            "cloacina-compiler",
            db[0],
            db[1],
            "--cargo-flags-replace",
            "build",
            "--cargo-flags-replace",
            "--lib",
            "--cargo-flags-replace=--locked",
        ])
        .unwrap();
        assert_eq!(cli.cargo_flags_replace, ["build", "--lib", "--locked"]);

        let cli = Cli::try_parse_from([
            "cloacina-compiler",
            db[0],
            db[1],
            "--cargo-flag",
            "--features",
            "--cargo-flag",
            "fast",
        ])
        .unwrap();
        assert_eq!(cli.cargo_flags, ["--features", "fast"]);
    }

    #[test]
    fn parse_size_plain_bytes() {
        assert_eq!(parse_size("0").unwrap(), 0);
        assert_eq!(parse_size("4096").unwrap(), 4096);
    }

    #[test]
    fn parse_size_kilo_suffix() {
        assert_eq!(parse_size("1K").unwrap(), 1024);
        assert_eq!(parse_size("512k").unwrap(), 512 * 1024);
    }

    #[test]
    fn parse_size_mega_suffix() {
        assert_eq!(parse_size("1M").unwrap(), 1024 * 1024);
        assert_eq!(parse_size("128m").unwrap(), 128 * 1024 * 1024);
    }

    #[test]
    fn parse_size_giga_suffix() {
        assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size("4g").unwrap(), 4u64 * 1024 * 1024 * 1024);
    }

    #[test]
    fn parse_size_rejects_empty() {
        assert!(parse_size("").is_err());
    }

    #[test]
    fn parse_size_rejects_unknown_suffix() {
        let err = parse_size("4T").unwrap_err();
        assert!(err.contains("'T'"), "error should name the suffix: {err}");
    }

    #[test]
    fn parse_size_rejects_garbage_number() {
        assert!(parse_size("abc").is_err());
        assert!(parse_size("abcG").is_err());
    }

    #[test]
    fn parse_size_overflow() {
        // u64::MAX in GiB: 17_179_869_184 G would overflow.
        let err = parse_size("18446744073709551616G").unwrap_err();
        assert!(
            err.contains("invalid number") || err.contains("overflow"),
            "expected overflow / parse error, got: {err}"
        );
    }

    // CLOACINA-T-1048: the unpack limit is a setting.
    #[test]
    fn max_unpacked_bytes_flag_defaults_to_500_mib_and_is_read() {
        use clap::Parser;
        let db = ["--database-url", "postgres://u:p@h:5432/d"];
        let cli = super::Cli::try_parse_from(["cloacina-compiler", db[0], db[1]]).unwrap();
        assert_eq!(cli.max_unpacked_bytes, 524_288_000);
        let cli = super::Cli::try_parse_from([
            "cloacina-compiler",
            db[0],
            db[1],
            "--max-unpacked-bytes",
            "1073741824",
        ])
        .unwrap();
        assert_eq!(cli.max_unpacked_bytes, 1_073_741_824);
    }

    /// CLOACINA-T-1398: the file of extra CA certificates has no default
    /// value. The flag and the variable name a path.
    #[test]
    fn extra_ca_bundle_is_unset_by_default_and_names_a_path() {
        use clap::{CommandFactory, Parser};
        let db = ["--database-url", "postgres://u:p@h:5432/d"];
        let cli = super::Cli::try_parse_from(["cloacina-compiler", db[0], db[1]]).unwrap();
        assert_eq!(cli.extra_ca_bundle, None);
        let cli = super::Cli::try_parse_from([
            "cloacina-compiler",
            db[0],
            db[1],
            "--extra-ca-bundle",
            "/etc/cloacina/extra-ca/ca-bundle.pem",
        ])
        .unwrap();
        assert_eq!(
            cli.extra_ca_bundle,
            Some(std::path::PathBuf::from(
                "/etc/cloacina/extra-ca/ca-bundle.pem"
            ))
        );
        let command = super::Cli::command();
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

    /// CLOACINA-T-1408: `--build-id` takes a package id, `--maintenance` is a
    /// switch, and with neither the compiler runs the claim loop.
    #[test]
    fn one_shot_flags_are_read_and_off_by_default() {
        let db = ["--database-url", "x"];
        let cli = super::Cli::try_parse_from(["cloacina-compiler", db[0], db[1]]).unwrap();
        assert_eq!(cli.build_id, None);
        assert!(!cli.maintenance);

        let id = "4a1f2c3d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
        let cli = super::Cli::try_parse_from([
            "cloacina-compiler",
            db[0],
            db[1],
            "--tenant-schema",
            "acme",
            "--build-id",
            id,
        ])
        .unwrap();
        assert_eq!(cli.build_id, Some(id.parse().unwrap()));
        assert_eq!(cli.tenant_schema.as_deref(), Some("acme"));

        let cli = super::Cli::try_parse_from(["cloacina-compiler", db[0], db[1], "--maintenance"])
            .unwrap();
        assert!(cli.maintenance);
    }

    /// CLOACINA-T-1408: the compiler refuses the two one-shot modes together
    /// at start. It also refuses each one with a per-target build.
    #[test]
    fn one_shot_flags_conflict() {
        let id = "4a1f2c3d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
        let base = ["cloacina-compiler", "--database-url", "x"];
        for extra in [
            vec!["--build-id", id, "--maintenance"],
            vec!["--build-id", id, "--build-target", "x86_64-linux"],
            vec!["--maintenance", "--build-target", "x86_64-linux"],
        ] {
            let args: Vec<&str> = base.iter().copied().chain(extra.iter().copied()).collect();
            let err = match super::Cli::try_parse_from(&args) {
                Ok(_) => panic!("{extra:?} must be refused"),
                Err(err) => err,
            };
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{extra:?}: {err}"
            );
        }
    }

    /// CLOACINA-T-1484: the flags of the fetch container and of the build
    /// container after it. Each needs `--build-id` or `--maintenance`, and
    /// `--fetch-only` needs both folders.
    #[test]
    fn fetch_flags_are_read_and_need_their_partners() {
        let id = "4a1f2c3d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
        let base = ["cloacina-compiler", "--database-url", "x"];
        let parse = |extra: &[&str]| {
            let args: Vec<&str> = base.iter().chain(extra.iter()).copied().collect();
            super::Cli::try_parse_from(args)
        };
        let cli = parse(&[
            "--build-id",
            id,
            "--fetch-only",
            "--fetch-dir",
            "/f",
            "--fetch-private-dir",
            "/p",
            "--package-sources",
            "/s/operator",
            "--package-sources",
            "/s/server",
        ])
        .unwrap();
        assert!(cli.fetch_only);
        assert_eq!(cli.fetch_dir, Some(PathBuf::from("/f")));
        assert_eq!(cli.fetch_private_dir, Some(PathBuf::from("/p")));
        assert_eq!(
            cli.package_sources,
            vec![PathBuf::from("/s/operator"), PathBuf::from("/s/server")]
        );

        let cli = parse(&["--build-id", id, "--fetch-dir", "/f"]).unwrap();
        assert!(!cli.fetch_only);

        // CLOACINA-T-1496: a maintenance build has the two containers too.
        let cli = parse(&[
            "--maintenance",
            "--fetch-only",
            "--fetch-dir",
            "/f",
            "--fetch-private-dir",
            "/p",
            "--package-sources",
            "/s/operator",
        ])
        .unwrap();
        assert!(cli.maintenance && cli.fetch_only);
        let cli = parse(&["--maintenance", "--fetch-dir", "/f"]).unwrap();
        assert!(cli.maintenance && !cli.fetch_only);

        for refused in [
            vec!["--fetch-dir", "/f"],
            vec![
                "--fetch-only",
                "--fetch-dir",
                "/f",
                "--fetch-private-dir",
                "/p",
            ],
            vec!["--build-id", id, "--fetch-only", "--fetch-dir", "/f"],
            vec!["--maintenance", "--fetch-only", "--fetch-dir", "/f"],
            vec!["--build-id", id, "--package-sources", "/s"],
            vec!["--maintenance", "--package-sources", "/s"],
        ] {
            assert!(parse(&refused).is_err(), "{refused:?} must be refused");
        }
    }

    /// CLOACINA-T-1408: the compiler refuses a `--build-id` that is not a
    /// UUID.
    #[test]
    fn build_id_must_be_a_uuid() {
        assert!(
            super::Cli::try_parse_from([
                "cloacina-compiler",
                "--database-url",
                "x",
                "--build-id",
                "not-a-uuid",
            ])
            .is_err()
        );
    }

    /// CLOACINA-T-1074: the time limit of the describe step is a setting.
    #[test]
    fn describe_timeout_flag_defaults_to_120_seconds_and_is_read() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(["cloacina-compiler", "--database-url", "x"]).unwrap();
        assert_eq!(cli.describe_timeout_s, 120);
        let cli = super::Cli::try_parse_from([
            "cloacina-compiler",
            "--database-url",
            "x",
            "--describe-timeout-s",
            "30",
        ])
        .unwrap();
        assert_eq!(cli.describe_timeout_s, 30);
    }

    /// CLOACINA-T-1073: the Python vendoring flags.
    #[test]
    fn python_flags_default_to_the_agent_image_and_are_read() {
        use super::Cli;
        use clap::Parser;
        use std::path::PathBuf;

        let cli = Cli::try_parse_from(["cloacina-compiler", "--database-url", "x"]).unwrap();
        assert!(cli.python_platform.is_empty());
        assert_eq!(cli.python_version, "3.11");
        assert_eq!(cli.uv, PathBuf::from("uv"));
        assert!(!cli.python_offline);
        assert!(cli.python_index_url.is_none());
        assert!(cli.python_wheel_dir.is_none());
        assert!(cli.python_uv_cache_dir.is_none());

        let cli = Cli::try_parse_from([
            "cloacina-compiler",
            "--database-url",
            "x",
            "--python-platform",
            "x86_64-linux,aarch64-macos",
            "--python-platform",
            "aarch64-linux",
            "--python-version",
            "3.12",
            "--python-offline",
            "--python-wheel-dir",
            "/opt/cloacina/wheels",
            "--python-uv-cache-dir",
            "/var/cache/uv",
            "--python-index-url",
            "https://mirror.example.invalid/simple",
            "--uv",
            "/usr/local/bin/uv",
        ])
        .unwrap();
        assert_eq!(
            cli.python_platform,
            vec!["x86_64-linux", "aarch64-macos", "aarch64-linux"]
        );
        assert_eq!(cli.python_version, "3.12");
        assert!(cli.python_offline);
        assert_eq!(
            cli.python_wheel_dir,
            Some(PathBuf::from("/opt/cloacina/wheels"))
        );
        assert_eq!(
            cli.python_uv_cache_dir,
            Some(PathBuf::from("/var/cache/uv"))
        );
        assert_eq!(
            cli.python_index_url.as_deref(),
            Some("https://mirror.example.invalid/simple")
        );
        assert_eq!(cli.uv, PathBuf::from("/usr/local/bin/uv"));
    }
}
