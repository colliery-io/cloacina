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

//! The builds of each tenant (CLOACINA-T-1034, CLOACINA-T-1409).
//!
//! A package build runs as a Kubernetes Job ([`KubeBuilds`]) or a Docker
//! container ([`DockerBuilds`], CLOACINA-T-1410). It runs
//! `cloacina-compiler --build-id <id>` for one claimed row, and ends. The
//! fleet loop decides when ([`super::builds`]). This module makes, lists and
//! deletes the builds, for each tenant, `public` included (CLOACINA-T-1063).
//!
//! A build connects with the build role of its tenant (CLOACINA-T-1063). That
//! role reaches only the four build tables of the schema of the tenant. The
//! server sets a new password only when the tenant has no live build. It
//! writes the URL only where the builds read it ([`BuildCredentials`]).
//!
//! [`CompilerKubeOps`] holds the Kubernetes side, and
//! [`CompilerContainerOps`] holds the Docker side. Thus the tests need no
//! cluster and no daemon.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::ActuatorError;
use super::builds::{BuildRun, BuildStart, BuildState, FailureKind, LiveBuild};
use super::kubernetes::{AgentResources, tenant_namespace};
use cloacina::cloacina_workflow_plugin::{BuildLimits, BuildPolicy, BuildValues};

/// The name of the compiler `NetworkPolicy` of a tenant. It is also the value
/// of the `app.kubernetes.io/name` label of the build pods. It is also the
/// name of the `Deployment` that an older server ran, which the upgrade
/// deletes.
pub const COMPILER_NAME: &str = "cloacina-compiler";
/// The name of the `Secret` that holds the database URL of the builds.
pub const COMPILER_SECRET_NAME: &str = "cloacina-compiler-db";
/// The key of the database URL in [`COMPILER_SECRET_NAME`].
pub const COMPILER_SECRET_KEY: &str = "database-url";
/// The key of the Python package index URL in [`COMPILER_SECRET_NAME`]
/// (CLOACINA-T-1117). The server writes it empty. Since CLOACINA-T-1484 the
/// URL is in the package sources Secret. The empty value clears the copy of
/// an older server.
pub const COMPILER_SECRET_INDEX_KEY: &str = "python-index-url";
/// The name of the fetch container of a build Job (CLOACINA-T-1484).
pub const FETCH_CONTAINER_NAME: &str = "fetch";
/// Where the fetch container mounts the package sources Secrets. Each Secret
/// gets a folder with its name (CLOACINA-T-1484).
const PACKAGE_SOURCES_DIR: &str = "/var/cloacina/package-sources";
/// The private folder of the fetch container: an emptyDir in memory that the
/// build container does not mount (CLOACINA-T-1484).
const FETCH_PRIVATE_DIR: &str = "/var/cloacina/fetch-private";
/// The folder that the fetch container and the build container share, in
/// the home (CLOACINA-T-1484).
const FETCH_DIR: &str = "/var/cloacina/home/fetch";
/// The name of a build Job: this prefix and the id of the row. For a
/// maintenance build, it is this prefix, `maintenance-` and a random suffix.
pub const BUILD_JOB_PREFIX: &str = "cloacina-build-";

const LABEL_APP: &str = "app.kubernetes.io/name";
const LABEL_COMPONENT: &str = "app.kubernetes.io/component";
const LABEL_MANAGED: &str = "cloacina.managed";
const LABEL_TENANT: &str = "cloacina.tenant";
/// The label of a build Job and its pod: the id of the row, or
/// [`MAINTENANCE`].
pub const LABEL_BUILD: &str = "cloacina.build";
/// The [`LABEL_BUILD`] (and [`DOCKER_LABEL_BUILD_ID`]) of a maintenance
/// build.
pub const MAINTENANCE: &str = "maintenance";

/// The uid and gid of a hardened build pod. The agents use the same values.
const COMPILER_RUN_AS: i64 = 10001;
/// Where a hardened pod mounts its writable volumes.
const HOME_DIR: &str = "/var/cloacina/home";
const CARGO_HOME_DIR: &str = "/var/cloacina/cargo";
/// The `uv` cache of a hardened pod. It has its own emptyDir, so the cache
/// does not fill the home, which holds the build folder (CLOACINA-T-1117).
const UV_CACHE_DIR: &str = "/var/cloacina/uv-cache";
/// Where a build mounts the cache volume (CLOACINA-T-1117). The cargo home,
/// the target folders and the `uv` cache are folders in it.
const CACHE_DIR: &str = "/var/cloacina/cache";
/// The name of the cache PersistentVolumeClaim of a tenant.
pub const COMPILER_CACHE_CLAIM_NAME: &str = "cloacina-compiler-cache";
/// The build timeout of the compiler when the setting has no value
/// (`--build-timeout-s`).
const DEFAULT_BUILD_TIMEOUT_S: u64 = 600;
/// The name of the `Secret` in a tenant namespace with the object storage keys
/// of the build cache `sccache` (CLOACINA-T-1411). It is a copy of the keys
/// that the server reads at start.
pub const SCCACHE_SECRET_NAME: &str = "cloacina-compiler-sccache";
/// The key of the access key id in [`SCCACHE_SECRET_NAME`].
pub const SCCACHE_SECRET_ACCESS_KEY_ID: &str = "access-key-id";
/// The key of the secret access key in [`SCCACHE_SECRET_NAME`].
pub const SCCACHE_SECRET_SECRET_ACCESS_KEY: &str = "secret-access-key";
/// The time that a Job has after the build timeout: the describe timeout
/// (120 s) and 300 s more. The compiler stops a slow build first. The deadline
/// is the backstop (COLLIERY-I-0705, decision 4).
const JOB_DEADLINE_MARGIN_S: u64 = 420;
/// How long an ended Job stays when the server does not delete it.
const JOB_TTL_S: u64 = 3600;

/// Private and link-local IPv4 ranges. The `internet` crate egress does not
/// include them. Thus a build cannot reach the cluster, the node or a cloud
/// metadata address through that rule.
const NOT_INTERNET: [&str; 5] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "169.254.0.0/16",
];

/// The Docker labels of a build container. Not `cloacina.managed`, because the
/// agent reconcile counts each container with that label as an agent.
const DOCKER_LABEL_COMPILER: &str = "cloacina.compiler";
const DOCKER_LABEL_TENANT: &str = "cloacina.compiler-tenant";
/// The Docker label of a build container: the id of the row, or
/// [`MAINTENANCE`]. A compiler container without it is the long-running
/// compiler of an older server (CLOACINA-T-1410).
pub const DOCKER_LABEL_BUILD_ID: &str = "cloacina.build-id";

// ---------------------------------------------------------------------------
// The build role's credential (CLOACINA-T-1063)
// ---------------------------------------------------------------------------

/// Gives the build role of a tenant a new password. The build side calls it
/// when it starts a build of a tenant with no live build. It writes the URL
/// only where the builds read it. Only the Secret (Kubernetes) or the memory
/// of the server (Docker) keeps the password.
#[async_trait]
pub trait BuildCredentials: Send + Sync {
    async fn issue(
        &self,
        tenant_id: &str,
    ) -> Result<cloacina::database::BuildCredential, ActuatorError>;
}

/// [`BuildCredentials`] on the admin database of the server.
pub struct AdminBuildCredentials {
    admin: cloacina::database::Database,
}

impl AdminBuildCredentials {
    pub fn new(admin: cloacina::database::Database) -> Self {
        Self { admin }
    }
}

#[async_trait]
impl BuildCredentials for AdminBuildCredentials {
    async fn issue(
        &self,
        tenant_id: &str,
    ) -> Result<cloacina::database::BuildCredential, ActuatorError> {
        cloacina::database::DatabaseAdmin::new(self.admin.clone())
            .issue_build_password(tenant_id)
            .await
            .map_err(|e| {
                ActuatorError::Substrate(format!(
                    "build role password for tenant '{tenant_id}': {e}"
                ))
            })
    }
}

// ---------------------------------------------------------------------------
// The package sources of a tenant (CLOACINA-T-1483)
// ---------------------------------------------------------------------------

/// Reads the package sources of a tenant, with their credentials, for the
/// Secret [`crate::package_sources::PACKAGE_SOURCES_SECRET_NAME`] that the
/// build side writes before each build.
#[async_trait]
pub trait PackageSourceReader: Send + Sync {
    async fn sources(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<crate::package_sources::PackageSource>, ActuatorError>;
}

/// [`PackageSourceReader`] over the admin database of the server and its
/// secrets key.
pub struct AdminPackageSources {
    admin: cloacina::database::Database,
}

impl AdminPackageSources {
    pub fn new(admin: cloacina::database::Database) -> Self {
        Self { admin }
    }
}

#[async_trait]
impl PackageSourceReader for AdminPackageSources {
    async fn sources(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<crate::package_sources::PackageSource>, ActuatorError> {
        let rows = cloacina::dal::DAL::new(self.admin.clone())
            .tenant_package_sources()
            .list(tenant_id)
            .await
            .map_err(|e| {
                ActuatorError::Substrate(format!(
                    "package sources of tenant '{tenant_id}' do not read: {e}"
                ))
            })?;
        let kek = crate::package_sources::server_kek();
        rows.iter()
            .map(|row| {
                crate::package_sources::open(row, kek.as_deref())
                    .map_err(|e| ActuatorError::Substrate(format!("tenant '{tenant_id}': {e}")))
            })
            .collect()
    }
}

/// The URL that the builds of a tenant connect with. It is the database URL of
/// the builds (where they reach the database), with the build role as its
/// user.
pub fn build_role_url(
    database_url: &str,
    credential: &cloacina::database::BuildCredential,
) -> Result<String, ActuatorError> {
    cloacina::database::connection::inject_credentials(
        database_url,
        &credential.role,
        &credential.password,
    )
    .ok_or_else(|| {
        ActuatorError::Substrate(
            "the compilers' database URL cannot take the build role's credentials".to_string(),
        )
    })
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Where a build can fetch crates from, in the `NetworkPolicy` of the
/// compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrateEgress {
    /// TCP 443 to each public IPv4 address, without the private and link-local
    /// ranges. The default.
    Internet,
    /// Each destination and port.
    All,
    /// Only DNS, the database and the listed CIDRs. This is for an install that
    /// builds from a vendor directory or a mirror.
    None,
}

/// The settings of the tenant builds for the full server, read from the
/// environment ([`CompilerSettings::from_env`]).
#[derive(Clone)]
pub struct CompilerSettings {
    /// The compiler image (`CLOACINA_TENANT_COMPILER_IMAGE`).
    pub image: String,
    /// The database URL that the builds connect with
    /// (`CLOACINA_TENANT_COMPILER_DATABASE_URL`, default: the URL of the server).
    pub database_url: String,
    /// The full cargo flag list (`CLOACINA_TENANT_COMPILER_CARGO_FLAGS`, with
    /// spaces between the flags). The compiler gets it as `--cargo-flags-replace`.
    /// Empty: the default of the compiler (`build --release --lib --frozen
    /// --offline`).
    pub cargo_flags: Vec<String>,
    /// `--dev-workspace`: a path in the image
    /// (`CLOACINA_TENANT_COMPILER_DEV_WORKSPACE`). Development only.
    pub dev_workspace: Option<String>,
    /// `--vendor-dir`: a path in the image
    /// (`CLOACINA_TENANT_COMPILER_VENDOR_DIR`).
    pub vendor_dir: Option<String>,
    /// `--cargo-target-dir` (`CLOACINA_TENANT_COMPILER_TARGET_DIR`, default
    /// `/workspace/target`) when the caches are not on the cache volume. A
    /// hardened pod mounts an emptyDir there.
    pub target_dir: String,
    /// `--build-timeout-s` (`CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S`).
    /// `None`: the default of the compiler (600).
    pub build_timeout_s: Option<u64>,
    /// `--build-rlimit-mem` (`CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM`,
    /// default `8G`). It is the address space limit of each process of a build,
    /// as bytes or with a `K`, `M` or `G` suffix. It is not the memory limit of
    /// the container (`resources`).
    pub build_rlimit_mem: String,
    /// The maximum number of live builds in the cluster
    /// (`CLOACINA_TENANT_COMPILER_MAX_BUILDS`, default 16). A tenant has 4 at
    /// most ([`super::builds::MAX_BUILDS_PER_TENANT`]).
    pub max_builds: u32,
    /// The requests and limits of a build container
    /// (`CLOACINA_TENANT_COMPILER_CPU_REQUEST`, `_MEMORY_REQUEST`, `_CPU_LIMIT`,
    /// `_MEMORY_LIMIT`). `CARGO_BUILD_JOBS` is the CPU limit, rounded up. A
    /// package that declares no `[metadata.build]` gets these values
    /// (CLOACINA-T-1485).
    pub resources: AgentResources,
    /// The cap of each value that a package can declare in `[metadata.build]`
    /// (CLOACINA-T-1485): `CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST`,
    /// `_MAX_MEMORY_REQUEST`, `_MAX_CPU_LIMIT`, `_MAX_MEMORY_LIMIT` and
    /// `_MAX_BUILD_TIMEOUT_S`. When a cap has no value, the cap is the default.
    pub build_caps: BuildLimits,
    /// The size limit of the emptyDirs for the target directory and the cargo
    /// home with the cache `none` (`CLOACINA_TENANT_COMPILER_CACHE_SIZE`, default
    /// `8Gi`).
    pub cache_size: String,
    /// Pod hardening (`CLOACINA_TENANT_COMPILER_HARDENED`, default on): not root,
    /// a read-only root file system, no capabilities, and writable paths on
    /// volumes. Off: the pod runs as the image says, on the file system of the
    /// image. Use off for a development image only.
    pub hardened: bool,
    /// The crate egress of the NetworkPolicy
    /// (`CLOACINA_TENANT_COMPILER_EGRESS`: `internet`, `all` or `none`).
    pub crate_egress: CrateEgress,
    /// More egress CIDRs, on each port (`CLOACINA_TENANT_COMPILER_EGRESS_CIDRS`,
    /// with commas between them). Examples are a registry mirror, a git host or a
    /// proxy.
    pub egress_cidrs: Vec<String>,
    /// The CIDRs of the database (`CLOACINA_TENANT_COMPILER_DATABASE_CIDRS`).
    /// Empty: the policy allows the database port to each destination.
    pub database_cidrs: Vec<String>,
    /// The Docker network of a build container (`CLOACINA_AGENT_NETWORK`, the
    /// network of the agents). Only the Docker actuator uses it.
    pub docker_network: Option<String>,
    /// The size limit of the home emptyDir of a hardened pod, which holds the
    /// build folder (`CLOACINA_TENANT_COMPILER_HOME_SIZE`, default `4Gi`).
    pub home_size: String,
    /// The Python settings of the compiler (CLOACINA-T-1117).
    pub python: TenantPythonSettings,
    /// The build cache (CLOACINA-T-1117, CLOACINA-T-1409).
    pub cache: BuildCacheSettings,
    /// The PEM of the extra CA certificates of the server (CLOACINA-T-1398). On
    /// Kubernetes, the tenant namespace gets it as the Secret
    /// [`super::kubernetes::EXTRA_CA_SECRET_NAME`], and the build pod mounts it.
    /// `None`: neither occurs.
    pub extra_ca_bundle: Option<String>,
}

/// Where the builds keep their caches (`CLOACINA_TENANT_COMPILER_CACHE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKind {
    /// The cargo home, the target directory and the `uv` cache are emptyDirs
    /// (Kubernetes) or the folders of the image (Docker). Each build starts cold.
    None,
    /// One volume for each tenant holds the three caches, with a target folder
    /// for each package name. On Kubernetes with hardened pods, it is the claim
    /// `cloacina-compiler-cache`. On Docker, it is the named volume
    /// `cloacina-compiler-cache-<tenant>`. The default.
    Volume,
    /// sccache keeps the compiled dependencies in an S3-compatible bucket
    /// ([`SccacheSettings`], CLOACINA-T-1411). The cargo home and the target
    /// directory are emptyDirs (Kubernetes) or the folders of the image (Docker).
    /// Use it only with single trust, because all tenants use one key.
    Sccache,
}

/// The object storage of the build cache `sccache` (CLOACINA-T-1411), from
/// `CLOACINA_TENANT_COMPILER_SCCACHE_*`.
///
/// All tenants use one key pair. The builds of each tenant write under
/// `<key_prefix>/<tenant>/`. But the build code of a tenant (a `build.rs`, a
/// proc macro) can read the key and write under the prefix of another tenant.
/// So the server accepts this cache only with single trust
/// ([`CompilerSettings::check_trust`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SccacheSettings {
    /// `_BUCKET`. Required.
    pub bucket: String,
    /// `_ENDPOINT`: the URL of an S3-compatible store, with `http://` or
    /// `https://`. `None`: AWS S3.
    pub endpoint: Option<String>,
    /// `_REGION`. Required without an endpoint; `auto` with an endpoint.
    pub region: String,
    /// `_KEY_PREFIX`, default `cloacina`. The builds of a tenant use
    /// `<key_prefix>/<tenant>`.
    pub key_prefix: String,
    /// `_ACCESS_KEY_ID`. Required.
    pub access_key_id: String,
    /// `_SECRET_ACCESS_KEY`. Required.
    pub secret_access_key: String,
}

impl std::fmt::Debug for SccacheSettings {
    /// This never prints the keys.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SccacheSettings")
            .field("bucket", &self.bucket)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("key_prefix", &self.key_prefix)
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .finish()
    }
}

impl SccacheSettings {
    /// The sccache variables of the builds of a tenant, without the keys.
    fn env(&self, tenant_id: &str) -> Vec<(String, String)> {
        let mut env = vec![
            ("RUSTC_WRAPPER".to_string(), "sccache".to_string()),
            ("SCCACHE_BUCKET".to_string(), self.bucket.clone()),
            ("SCCACHE_REGION".to_string(), self.region.clone()),
            (
                "SCCACHE_S3_KEY_PREFIX".to_string(),
                format!("{}/{tenant_id}", self.key_prefix),
            ),
        ];
        if let Some(endpoint) = &self.endpoint {
            env.push(("SCCACHE_ENDPOINT".to_string(), endpoint.clone()));
        }
        // The compiler gives these variables to the cargo build only when
        // this is set (`--sccache`).
        env.push(("CLOACINA_COMPILER_SCCACHE".to_string(), "true".to_string()));
        env
    }
}

/// The access mode of the cache claim
/// (`CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheAccessMode {
    /// One node at a time. The build pods of a tenant get a pod affinity to each
    /// other, so they run on one node. The default.
    ReadWriteOnce,
    /// Many nodes: no affinity.
    ReadWriteMany,
}

impl CacheAccessMode {
    fn as_str(self) -> &'static str {
        match self {
            CacheAccessMode::ReadWriteOnce => "ReadWriteOnce",
            CacheAccessMode::ReadWriteMany => "ReadWriteMany",
        }
    }
}

/// The build cache (CLOACINA-T-1117, CLOACINA-T-1409).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildCacheSettings {
    pub kind: CacheKind,
    /// The requested size of the claim
    /// (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE`, default `20Gi`). That is the
    /// sum of the emptyDir limits that it replaces: 8Gi cargo home, 8Gi target
    /// directory and 4Gi `uv` cache.
    pub size: String,
    /// The storage class of the claim
    /// (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS`). `None`: no
    /// `storageClassName`, so the cluster uses its default class.
    pub storage_class: Option<String>,
    pub access_mode: CacheAccessMode,
    /// The bucket and keys, only with [`CacheKind::Sccache`].
    pub sccache: Option<SccacheSettings>,
}

impl Default for BuildCacheSettings {
    fn default() -> Self {
        Self {
            kind: CacheKind::Volume,
            size: "20Gi".to_string(),
            storage_class: None,
            access_mode: CacheAccessMode::ReadWriteOnce,
            sccache: None,
        }
    }
}

/// Whether `raw` is a Kubernetes storage quantity above zero: a number with
/// an optional binary or decimal suffix (`20Gi`, `500M`, `1.5Ti`).
fn valid_storage_quantity(raw: &str) -> bool {
    const SUFFIXES: [&str; 12] = [
        "Ki", "Mi", "Gi", "Ti", "Pi", "Ei", "k", "M", "G", "T", "P", "E",
    ];
    let number = SUFFIXES
        .iter()
        .find_map(|s| raw.strip_suffix(s))
        .unwrap_or(raw);
    let mut parts = number.splitn(2, '.');
    let whole = parts.next().unwrap_or("");
    let fraction = parts.next();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    digits(whole)
        && fraction.is_none_or(digits)
        && number.chars().any(|c| c.is_ascii_digit() && c != '0')
}

/// Reads `CLOACINA_TENANT_COMPILER_SCCACHE_*` (CLOACINA-T-1411). `get` gives
/// a trimmed value that is not empty.
fn sccache_settings(get: &impl Fn(&str) -> Option<String>) -> Result<SccacheSettings, String> {
    let required = |key: &str| {
        get(key).ok_or_else(|| {
            format!("{key}: not set. CLOACINA_TENANT_COMPILER_CACHE=sccache needs it")
        })
    };
    let bucket = required("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET")?;
    let endpoint = get("CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT");
    if let Some(e) = &endpoint
        && !(e.starts_with("http://") || e.starts_with("https://"))
    {
        return Err(format!(
            "CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT: '{e}' does not start with http:// \
             or https://"
        ));
    }
    let region = match (get("CLOACINA_TENANT_COMPILER_SCCACHE_REGION"), &endpoint) {
        (Some(r), _) => r,
        (None, Some(_)) => "auto".to_string(),
        (None, None) => {
            return Err("CLOACINA_TENANT_COMPILER_SCCACHE_REGION: not set. Without \
                 CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT, sccache needs the region of the bucket"
                .to_string());
        }
    };
    let key_prefix = get("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX")
        .unwrap_or_else(|| "cloacina".to_string());
    if key_prefix.starts_with('/')
        || key_prefix.ends_with('/')
        || !key_prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        return Err(format!(
            "CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX: '{key_prefix}' is not a key prefix \
             (letters, digits, '-', '_', '.' and '/', with no '/' at the start or the end)"
        ));
    }
    Ok(SccacheSettings {
        bucket,
        endpoint,
        region,
        key_prefix,
        access_key_id: required("CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID")?,
        secret_access_key: required("CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY")?,
    })
}

/// Whether `raw` is a valid name of a storage class (a DNS subdomain).
fn valid_storage_class(raw: &str) -> bool {
    raw.len() <= 253
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        && raw.starts_with(|c: char| c.is_ascii_alphanumeric())
        && raw.ends_with(|c: char| c.is_ascii_alphanumeric())
}

/// The Python vendoring settings of the compiler of a tenant
/// (CLOACINA-T-1117), from `CLOACINA_TENANT_COMPILER_PYTHON_*`. The compiler
/// gets each setting with a value as its own `CLOACINA_COMPILER_PYTHON_*`
/// setting. For a setting with no value, the compiler keeps its default.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TenantPythonSettings {
    /// The platforms to vendor for (`_PYTHON_PLATFORMS`, with commas between
    /// them). Empty: the default of the compiler, `aarch64-linux` and
    /// `x86_64-linux`.
    pub platforms: Vec<String>,
    /// The Python version, `major.minor` (`_PYTHON_VERSION`). `None`: 3.11.
    pub version: Option<String>,
    /// The package index URL (`_PYTHON_INDEX_URL`). `None`: PyPI. It can hold a
    /// password, so it goes in the Secret, and never in the pod spec or a log.
    pub index_url: Option<String>,
    /// A folder of wheels in the compiler image (`_PYTHON_WHEEL_DIR`).
    pub wheel_dir: Option<String>,
    /// Vendor with no network (`_PYTHON_OFFLINE`).
    pub offline: bool,
    /// The `uv` cache folder (`_PYTHON_UV_CACHE_DIR`). `None`: in a hardened pod,
    /// its own emptyDir; else the default of `uv`.
    pub uv_cache_dir: Option<String>,
    /// The size limit of the `uv` cache emptyDir of a hardened pod
    /// (`_PYTHON_CACHE_SIZE`, default `4Gi`).
    pub cache_size: String,
}

impl std::fmt::Debug for TenantPythonSettings {
    /// The index URL can hold a password, so this never prints it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TenantPythonSettings")
            .field("platforms", &self.platforms)
            .field("version", &self.version)
            .field("index_url", &self.index_url.as_ref().map(|_| "<redacted>"))
            .field("wheel_dir", &self.wheel_dir)
            .field("offline", &self.offline)
            .field("uv_cache_dir", &self.uv_cache_dir)
            .field("cache_size", &self.cache_size)
            .finish()
    }
}

/// The bytes of a size for `--build-rlimit-mem` of the compiler. The compiler
/// reads a whole number of bytes above zero, or a number with the binary
/// suffix `K`, `M` or `G`. `None`: the compiler refuses the value. Each build
/// fails with such a value. So the server refuses the value at its own start.
fn build_size_bytes(raw: &str) -> Option<u64> {
    let (number, shift) = match raw.as_bytes().last() {
        Some(b'K' | b'k') => (&raw[..raw.len() - 1], 10),
        Some(b'M' | b'm') => (&raw[..raw.len() - 1], 20),
        Some(b'G' | b'g') => (&raw[..raw.len() - 1], 30),
        _ => (raw, 0),
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .and_then(|n| n.checked_mul(1u64 << shift))
}

/// `--build-rlimit-mem` of a build that declares its memory limit
/// (CLOACINA-T-1485). The operator's ratio of the address space limit to the
/// memory limit, applied to the declared limit and rounded up to a whole MiB.
/// The defaults `8G` and `6Gi` give a package with `12Gi` the limit `16384M`.
fn scaled_rlimit_mem(
    default_rlimit: &str,
    default_memory_limit: &str,
    memory_limit: &str,
) -> Result<String, String> {
    let rlimit = build_size_bytes(default_rlimit)
        .ok_or_else(|| format!("the build address space limit '{default_rlimit}' is not a size"))?;
    let default_memory = cloacina_api_types::parse_memory_bytes(default_memory_limit)?;
    let memory = cloacina_api_types::parse_memory_bytes(memory_limit)?;
    let bytes = (u128::from(memory) * u128::from(rlimit)).div_ceil(u128::from(default_memory));
    let mib = bytes.div_ceil(1 << 20);
    let value = format!("{mib}M");
    build_size_bytes(&value)
        .map(|_| value)
        .ok_or_else(|| format!("the memory limit '{memory_limit}' is too large"))
}

/// The resources and the timeout of one build (CLOACINA-T-1485): the
/// operator's default, with the values the package declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildResources {
    /// Requests and limits of the build container.
    pub resources: AgentResources,
    /// `--build-timeout-s`. `None`: the compiler's default.
    pub timeout_s: Option<u64>,
    /// `--build-rlimit-mem`.
    pub rlimit_mem: String,
}

/// A Kubernetes CPU quantity (`2`, `1.5`, `1500m`) as whole CPUs, rounded
/// up. `None`: not a quantity above zero.
fn cpus_rounded_up(raw: &str) -> Option<u32> {
    cloacina_api_types::parse_cpu_millis(raw)
        .ok()
        .and_then(|millis| u32::try_from(millis.div_ceil(1000)).ok())
}

impl std::fmt::Debug for CompilerSettings {
    /// The database URL holds a password, so this never prints it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompilerSettings")
            .field("image", &self.image)
            .field("database_url", &"<redacted>")
            .field("cargo_flags", &self.cargo_flags)
            .field("dev_workspace", &self.dev_workspace)
            .field("vendor_dir", &self.vendor_dir)
            .field("target_dir", &self.target_dir)
            .field("build_timeout_s", &self.build_timeout_s)
            .field("build_rlimit_mem", &self.build_rlimit_mem)
            .field("max_builds", &self.max_builds)
            .field("resources", &self.resources)
            .field("build_caps", &self.build_caps)
            .field("cache_size", &self.cache_size)
            .field("hardened", &self.hardened)
            .field("crate_egress", &self.crate_egress)
            .field("egress_cidrs", &self.egress_cidrs)
            .field("database_cidrs", &self.database_cidrs)
            .field("docker_network", &self.docker_network)
            .field("home_size", &self.home_size)
            .field("python", &self.python)
            .field("cache", &self.cache)
            .field("extra_ca_bundle", &self.extra_ca_bundle.is_some())
            .finish()
    }
}

impl CompilerSettings {
    /// The defaults, with the given database URL.
    pub fn with_database_url(database_url: &str) -> Self {
        Self {
            image: "cloacina-compiler:latest".to_string(),
            database_url: database_url.to_string(),
            cargo_flags: Vec::new(),
            dev_workspace: None,
            vendor_dir: None,
            target_dir: "/workspace/target".to_string(),
            build_timeout_s: None,
            build_rlimit_mem: "8G".to_string(),
            max_builds: 16,
            // COLLIERY-I-0705, decision 5: the request is near the peak of a
            // heavy build (one rustc of an AWS SDK crate holds about 3.7
            // GiB), because the pod lives only while it builds.
            resources: AgentResources {
                cpu_request: "1".to_string(),
                memory_request: "4Gi".to_string(),
                cpu_limit: "2".to_string(),
                memory_limit: "6Gi".to_string(),
            },
            build_caps: BuildLimits::default(),
            cache_size: "8Gi".to_string(),
            hardened: true,
            crate_egress: CrateEgress::Internet,
            egress_cidrs: Vec::new(),
            database_cidrs: Vec::new(),
            docker_network: None,
            home_size: "4Gi".to_string(),
            python: TenantPythonSettings {
                cache_size: "4Gi".to_string(),
                ..TenantPythonSettings::default()
            },
            cache: BuildCacheSettings::default(),
            extra_ca_bundle: None,
        }
    }

    /// Refuses the build cache `sccache` on a server without single trust
    /// (CLOACINA-T-1411). Its one key pair gets to the build code of each tenant.
    /// That code can read the key and write cache entries under the prefix of
    /// another tenant.
    pub fn check_trust(&self, single_trust: bool) -> Result<(), String> {
        if self.cache.kind == CacheKind::Sccache && !single_trust {
            return Err(
                "CLOACINA_TENANT_COMPILER_CACHE: sccache needs single trust \
                 (--single-trust). All tenants use one object storage key, and the build code \
                 of a tenant can read that key and write cache entries under the prefix of \
                 another tenant. Use none or volume, or run the server with single trust"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// The sccache variables of the builds of a tenant, without the keys. Empty
    /// when the cache is not `sccache`.
    fn sccache_env(&self, tenant_id: &str) -> Vec<(String, String)> {
        self.cache
            .sccache
            .as_ref()
            .map(|s| s.env(tenant_id))
            .unwrap_or_default()
    }

    /// Whether a build pod mounts the cache claim: the cache is `volume`, and
    /// hardening is on. Without hardening, a pod runs on the file system of the
    /// image.
    pub fn uses_cache_claim(&self) -> bool {
        self.hardened && self.cache.kind == CacheKind::Volume
    }

    /// Returns the default and the cap of the build values (CLOACINA-T-1485).
    /// Returns an error when a default is above its cap. A cap with no value is
    /// the default.
    pub fn build_policy(&self) -> Result<BuildPolicy, String> {
        let r = &self.resources;
        let default = BuildValues {
            cpu_request: r.cpu_request.clone(),
            cpu_limit: r.cpu_limit.clone(),
            memory_request: r.memory_request.clone(),
            memory_limit: r.memory_limit.clone(),
            timeout_s: self.build_timeout_s.unwrap_or(DEFAULT_BUILD_TIMEOUT_S),
        };
        let caps = &self.build_caps;
        let cap = |value: &Option<String>, default: &str| {
            value.clone().unwrap_or_else(|| default.to_string())
        };
        let cap = BuildValues {
            cpu_request: cap(&caps.cpu_request, &default.cpu_request),
            cpu_limit: cap(&caps.cpu_limit, &default.cpu_limit),
            memory_request: cap(&caps.memory_request, &default.memory_request),
            memory_limit: cap(&caps.memory_limit, &default.memory_limit),
            timeout_s: caps.timeout_s.unwrap_or(default.timeout_s),
        };
        BuildPolicy::new(default, cap)
    }

    /// Returns the resources of a build with the defaults. A package with no
    /// `[metadata.build]` and each Docker build use them.
    pub fn default_build_resources(&self) -> BuildResources {
        BuildResources {
            resources: self.resources.clone(),
            timeout_s: self.build_timeout_s,
            rlimit_mem: self.build_rlimit_mem.clone(),
        }
    }

    /// Returns the resources of the build of a package that declares
    /// `declared` (CLOACINA-T-1485). A package that declares nothing gets the
    /// defaults as they are. Returns an error when a declared value is over
    /// its cap now (the cap can go down after the upload). Then the server
    /// refuses the build. It never clamps a value.
    pub fn build_resources(&self, declared: &BuildLimits) -> Result<BuildResources, String> {
        if declared.is_empty() {
            return Ok(self.default_build_resources());
        }
        let values = self.build_policy()?.resolve(declared)?;
        let rlimit_mem = match &declared.memory_limit {
            Some(_) => scaled_rlimit_mem(
                &self.build_rlimit_mem,
                &self.resources.memory_limit,
                &values.memory_limit,
            )?,
            None => self.build_rlimit_mem.clone(),
        };
        Ok(BuildResources {
            resources: AgentResources {
                cpu_request: values.cpu_request,
                memory_request: values.memory_request,
                cpu_limit: values.cpu_limit,
                memory_limit: values.memory_limit,
            },
            timeout_s: declared.timeout_s.or(self.build_timeout_s),
            rlimit_mem,
        })
    }

    /// Returns the resources of a maintenance build (CLOACINA-T-1485). The
    /// build can rebuild each package of `limits` from kept source, one after
    /// the other. So it gets the largest of each value: the defaults, and the
    /// resolved values of each package. A package over a cap now adds
    /// nothing. The server refuses its own build, and its rebuild runs with
    /// the values of the other packages.
    pub fn maintenance_build_resources(&self, limits: &[BuildLimits]) -> BuildResources {
        let mut out = self.default_build_resources();
        for build in limits.iter().filter_map(|l| self.build_resources(l).ok()) {
            let larger_cpu = |a: &mut String, b: String| {
                if cloacina_api_types::parse_cpu_millis(&b).ok()
                    > cloacina_api_types::parse_cpu_millis(a).ok()
                {
                    *a = b;
                }
            };
            let larger_memory = |a: &mut String, b: String| {
                if cloacina_api_types::parse_memory_bytes(&b).ok()
                    > cloacina_api_types::parse_memory_bytes(a).ok()
                {
                    *a = b;
                }
            };
            let r = build.resources;
            larger_cpu(&mut out.resources.cpu_request, r.cpu_request);
            larger_cpu(&mut out.resources.cpu_limit, r.cpu_limit);
            larger_memory(&mut out.resources.memory_request, r.memory_request);
            larger_memory(&mut out.resources.memory_limit, r.memory_limit);
            if build_size_bytes(&build.rlimit_mem) > build_size_bytes(&out.rlimit_mem) {
                out.rlimit_mem = build.rlimit_mem;
            }
            let timeout = |t: Option<u64>| t.unwrap_or(DEFAULT_BUILD_TIMEOUT_S);
            if timeout(build.timeout_s) > timeout(out.timeout_s) {
                out.timeout_s = build.timeout_s;
            }
        }
        out
    }

    /// Reads the settings from the process environment. `Ok(None)`: tenant
    /// builds are off (`CLOACINA_TENANT_COMPILERS` is not true), which is the
    /// default. The function uses `server_database_url` when the builds have no
    /// URL of their own. An unusable value is an error, because the server must
    /// not start with only a part of the settings.
    pub fn from_env(server_database_url: &str) -> Result<Option<Self>, String> {
        Self::from_lookup(server_database_url, |key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] with a given lookup. Thus tests need no process
    /// environment.
    ///
    /// The function reads `CLOACINA_TENANT_COMPILERS` first. When it is not
    /// true, the function reads no other setting and returns `Ok(None)`. Then
    /// it starts from [`Self::with_database_url`], with the value of
    /// `CLOACINA_TENANT_COMPILER_DATABASE_URL` or else `server_database_url`.
    /// Then it applies each row of `TENANT_COMPILER_SETTINGS` in its order.
    ///
    /// Invariants: the function trims each value, and an empty value is no
    /// value. A setting with no value keeps its default. The settings that
    /// the function returns are complete and valid.
    ///
    /// Errors: the first row with an invalid value stops the read. The error
    /// starts with the name of the setting of that row. The function returns
    /// no part of the settings.
    ///
    /// Locking: the function takes no lock. It calls `lookup` one time or
    /// more for each setting.
    pub fn from_lookup(
        server_database_url: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let values = SettingValues { lookup: &lookup };
        if !values.flag("CLOACINA_TENANT_COMPILERS", false)? {
            return Ok(None);
        }
        let mut s = Self::with_database_url(
            &values
                .get("CLOACINA_TENANT_COMPILER_DATABASE_URL")
                .unwrap_or_else(|| server_database_url.to_string()),
        );
        for (key, apply) in TENANT_COMPILER_SETTINGS {
            apply(&mut s, &values, key)?;
        }
        // CLOACINA-T-1398: the bundle the server read at start.
        s.extra_ca_bundle = super::kubernetes::server_extra_ca_bundle();
        Ok(Some(s))
    }

    /// The target directory of a build. On the cache volume, each package name
    /// has its own folder. Then two builds of different packages do not wait on
    /// one cargo lock. A new version also finds the output of the last version.
    fn target_dir_for(&self, run: &BuildRun, on_volume: bool) -> String {
        if !on_volume {
            return self.target_dir.clone();
        }
        match run {
            BuildRun::Package { name, .. } => {
                let folder: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                format!("{CACHE_DIR}/target/{folder}")
            }
            BuildRun::Maintenance { .. } => format!("{CACHE_DIR}/target"),
        }
    }

    /// The arguments of a build (CLOACINA-T-1408): one row, or the maintenance
    /// passes. They do not hold the database URL, which is in the environment.
    /// `on_volume`: the caches are on the cache volume. `build`: the timeout
    /// and the address space limit of the build (CLOACINA-T-1485).
    pub fn build_args(
        &self,
        tenant_id: &str,
        run: &BuildRun,
        on_volume: bool,
        build: &BuildResources,
    ) -> Vec<String> {
        let mut args = match run {
            BuildRun::Package { id, .. } => vec!["--build-id".to_string(), id.to_string()],
            BuildRun::Maintenance { .. } => vec!["--maintenance".to_string()],
        };
        args.extend([
            "--tenant-schema".to_string(),
            tenant_id.to_string(),
            "--cargo-target-dir".to_string(),
            self.target_dir_for(run, on_volume),
        ]);
        if self.hardened {
            args.push("--home".to_string());
            args.push(HOME_DIR.to_string());
        }
        for flag in &self.cargo_flags {
            args.push(format!("--cargo-flags-replace={flag}"));
        }
        if let Some(secs) = build.timeout_s {
            args.push("--build-timeout-s".to_string());
            args.push(secs.to_string());
        }
        args.push("--build-rlimit-mem".to_string());
        args.push(build.rlimit_mem.clone());
        args
    }

    /// The environment of the compiler, without the database URL, as `(name,
    /// value)`. `on_volume`: the caches are on the cache volume.
    pub fn plain_env(&self, on_volume: bool) -> Vec<(String, String)> {
        let mut env = Vec::new();
        if let Some(dir) = &self.dev_workspace {
            env.push(("CLOACINA_COMPILER_DEV_WORKSPACE".to_string(), dir.clone()));
        }
        if let Some(dir) = &self.vendor_dir {
            env.push(("CLOACINA_COMPILER_VENDOR_DIR".to_string(), dir.clone()));
        }
        if self.hardened {
            env.push(("HOME".to_string(), HOME_DIR.to_string()));
        }
        if on_volume {
            env.push(("CARGO_HOME".to_string(), format!("{CACHE_DIR}/cargo")));
        } else if self.hardened {
            env.push(("CARGO_HOME".to_string(), CARGO_HOME_DIR.to_string()));
        }
        // CLOACINA-T-1117: the Python settings, as the compiler's own env
        // vars. The index URL is not here: it comes from the Secret.
        let py = &self.python;
        if !py.platforms.is_empty() {
            env.push((
                "CLOACINA_COMPILER_PYTHON_PLATFORMS".to_string(),
                py.platforms.join(","),
            ));
        }
        if let Some(v) = &py.version {
            env.push(("CLOACINA_COMPILER_PYTHON_VERSION".to_string(), v.clone()));
        }
        if let Some(dir) = &py.wheel_dir {
            env.push((
                "CLOACINA_COMPILER_PYTHON_WHEEL_DIR".to_string(),
                dir.clone(),
            ));
        }
        if py.offline {
            env.push((
                "CLOACINA_COMPILER_PYTHON_OFFLINE".to_string(),
                "true".to_string(),
            ));
        }
        let uv_cache = match (&py.uv_cache_dir, on_volume, self.hardened) {
            (Some(dir), _, _) => Some(dir.clone()),
            (None, true, _) => Some(format!("{CACHE_DIR}/uv")),
            (None, false, true) => Some(UV_CACHE_DIR.to_string()),
            (None, false, false) => None,
        };
        if let Some(dir) = uv_cache {
            env.push(("CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR".to_string(), dir));
        }
        env
    }
}

/// The value of `CLOACINA_MAX_UNPACKED_BYTES` for the compiler of a tenant.
/// It is the unpack limit of the server, when that limit is not the default
/// (CLOACINA-T-1117). The compiler refuses a vendored set that a loader with
/// this limit refuses.
fn unpack_limit_env() -> Option<(String, String)> {
    cloacina::cloacina_workflow_plugin::unpack_limit::child_env_value().map(|bytes| {
        (
            cloacina::cloacina_workflow_plugin::unpack_limit::MAX_UNPACKED_BYTES_ENV.to_string(),
            bytes,
        )
    })
}

/// The values of the tenant compiler settings, from the lookup of
/// [`CompilerSettings::from_lookup`]. Each function trims the value, and an
/// empty value is no value. Each error starts with the name of the setting.
struct SettingValues<'a> {
    lookup: &'a dyn Fn(&str) -> Option<String>,
}

impl SettingValues<'_> {
    /// The trimmed value of `key`. `None`: no value, or only spaces.
    fn get(&self, key: &str) -> Option<String> {
        (self.lookup)(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// A flag, with no case: `true`, `1`, `yes`, `on`, `false`, `0`, `no` or
    /// `off`. `default` when the setting has no value.
    fn flag(&self, key: &str, default: bool) -> Result<bool, String> {
        match self.get(key).map(|v| v.to_ascii_lowercase()) {
            None => Ok(default),
            Some(v) if matches!(v.as_str(), "true" | "1" | "yes" | "on") => Ok(true),
            Some(v) if matches!(v.as_str(), "false" | "0" | "no" | "off") => Ok(false),
            Some(v) => Err(format!("{key}: '{v}' is not true or false")),
        }
    }

    /// A whole number.
    fn number(&self, key: &str) -> Result<Option<u64>, String> {
        self.get(key)
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| format!("{key}: '{v}' is not a whole number"))
            })
            .transpose()
    }

    /// A value that `valid` accepts. `what` says what a valid value is.
    fn checked(
        &self,
        key: &str,
        valid: fn(&str) -> bool,
        what: &str,
    ) -> Result<Option<String>, String> {
        match self.get(key) {
            Some(v) if !valid(&v) => Err(format!("{key}: '{v}' is not {what}")),
            other => Ok(other),
        }
    }

    /// An absolute path.
    fn absolute(&self, key: &str) -> Result<Option<String>, String> {
        self.checked(key, |v| v.starts_with('/'), "an absolute path")
    }

    /// One of `choices`. With `lower`, the function reads the value with no
    /// case. `names` lists the choices for the error.
    fn choice<T: Copy>(
        &self,
        key: &str,
        lower: bool,
        choices: &[(&str, T)],
        names: &str,
    ) -> Result<Option<T>, String> {
        let Some(mut v) = self.get(key) else {
            return Ok(None);
        };
        if lower {
            v = v.to_ascii_lowercase();
        }
        match choices.iter().find(|(name, _)| *name == v) {
            Some((_, choice)) => Ok(Some(*choice)),
            None => Err(format!("{key}: '{v}' is not {names}")),
        }
    }

    /// CIDR blocks, with commas between them. The function ignores an empty
    /// part.
    fn cidrs(&self, key: &str) -> Result<Vec<String>, String> {
        let value = self.get(key).unwrap_or_default();
        let parts = value.split(',').map(str::trim).filter(|p| !p.is_empty());
        parts
            .map(|part| {
                if valid_cidr(part) {
                    Ok(part.to_string())
                } else {
                    Err(format!("{key}: '{part}' is not a CIDR block"))
                }
            })
            .collect()
    }

    /// A CPU quantity above zero (CLOACINA-T-1485).
    fn cpu(&self, key: &str) -> Result<Option<String>, String> {
        self.get(key)
            .map(|v| {
                cloacina_api_types::parse_cpu_millis(&v)
                    .map(|_| v.clone())
                    .map_err(|e| format!("{key}: {e}; a CPU quantity, for example 2 or 1500m"))
            })
            .transpose()
    }

    /// A memory quantity above zero (CLOACINA-T-1485).
    fn memory(&self, key: &str) -> Result<Option<String>, String> {
        self.get(key)
            .map(|v| {
                cloacina_api_types::parse_memory_bytes(&v)
                    .map(|_| v.clone())
                    .map_err(|e| format!("{key}: {e}; a memory quantity, for example 6Gi"))
            })
            .transpose()
    }
}

/// Writes `value` into `slot` when it is `Some`. Else `slot` keeps its
/// default.
fn set<T>(slot: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *slot = value;
    }
}

/// Whether `raw` is a Python version `major.minor`, for example `3.11`.
fn valid_python_version(raw: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    raw.split_once('.')
        .is_some_and(|(major, minor)| digits(major) && digits(minor))
}

/// Applies the value of one setting, or one check of the settings, to the
/// settings. The third argument is the name of the setting.
type ApplySetting = fn(&mut CompilerSettings, &SettingValues<'_>, &str) -> Result<(), String>;

/// The rows of [`CompilerSettings::from_lookup`], in the order that the
/// function applies them. Each row is the name of a setting and the function
/// that reads it. Two rows are checks of the settings that the rows before
/// them read. The error of a check starts with the name of its row.
///
/// Each setting is an environment variable of the server.
/// [`CompilerSettings::from_env`] reads it from the process environment. A
/// setting with no value keeps the default of
/// [`CompilerSettings::with_database_url`]. An invalid value stops the read
/// with an error, and the server does not start.
///
/// | Setting (`CLOACINA_TENANT_COMPILER_` and) | Default | Valid values |
/// |---|---|---|
/// | `IMAGE` | `cloacina-compiler:latest` | Each value |
/// | `CARGO_FLAGS` | The flags of the compiler | Each value, with spaces between the flags |
/// | `DEV_WORKSPACE` | No value | Each value |
/// | `VENDOR_DIR` | No value | Each value |
/// | `TARGET_DIR` | `/workspace/target` | An absolute path |
/// | `BUILD_TIMEOUT_S` | The timeout of the compiler | A whole number |
/// | `BUILD_RLIMIT_MEM` | `8G` | A size above zero, as bytes or with `K`, `M` or `G` |
/// | `MAX_BUILDS` | 16 | A whole number from 1 to 4294967295 |
/// | `CPU_REQUEST` | `1` | A CPU quantity above zero |
/// | `MEMORY_REQUEST` | `4Gi` | A memory quantity above zero |
/// | `CPU_LIMIT` | `2` | A CPU quantity above zero |
/// | `MEMORY_LIMIT` | `6Gi` | A memory quantity above zero |
/// | `MAX_CPU_REQUEST` | The CPU request | A CPU quantity above zero |
/// | `MAX_CPU_LIMIT` | The CPU limit | A CPU quantity above zero |
/// | `MAX_MEMORY_REQUEST` | The memory request | A memory quantity above zero |
/// | `MAX_MEMORY_LIMIT` | The memory limit | A memory quantity above zero |
/// | `MAX_BUILD_TIMEOUT_S` | The build timeout | A whole number above zero |
/// | `MAX_*` (check) | | Each cap at least its default, each request at most its limit |
/// | `CACHE_SIZE` | `8Gi` | Each value |
/// | `HARDENED` | On | A flag |
/// | `EGRESS` | `internet` | `internet`, `all` or `none`, with no case |
/// | `EGRESS_CIDRS` | No CIDR | CIDR blocks, with commas between them |
/// | `DATABASE_CIDRS` | No CIDR | CIDR blocks, with commas between them |
/// | `CLOACINA_AGENT_NETWORK` (the full name) | No value | Each value |
/// | `HOME_SIZE` | `4Gi` | Each value |
/// | `CACHE` | `volume` | `none`, `volume` or `sccache`, with no case. With `sccache`, the `SCCACHE_*` settings must be valid |
/// | `CACHE_ACCESS_MODE` | `ReadWriteOnce` | `ReadWriteOnce` or `ReadWriteMany` |
/// | `CACHE_CLAIM_SIZE` | `20Gi` | A storage quantity above zero |
/// | `CACHE_CLAIM_STORAGE_CLASS` | The default class of the cluster | A storage class name |
/// | `PYTHON_PLATFORMS` | The platforms of the compiler | Supported platforms, with commas between them |
/// | `PYTHON_VERSION` | The version of the compiler | `major.minor` |
/// | `PYTHON_INDEX_URL` | PyPI | Each value |
/// | `PYTHON_WHEEL_DIR` | No value | An absolute path |
/// | `PYTHON_OFFLINE` | Off | A flag |
/// | `PYTHON_UV_CACHE_DIR` | No value | An absolute path |
/// | `PYTHON_CACHE_SIZE` | `4Gi` | Each value |
/// | `PYTHON_OFFLINE` (check) | | When hardened and offline, `PYTHON_WHEEL_DIR` has a value |
///
/// A flag is `true`, `1`, `yes`, `on`, `false`, `0`, `no` or `off`, with no
/// case.
const TENANT_COMPILER_SETTINGS: &[(&str, ApplySetting)] = &[
    ("CLOACINA_TENANT_COMPILER_IMAGE", |s, v, key| {
        set(&mut s.image, v.get(key));
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_CARGO_FLAGS", |s, v, key| {
        s.cargo_flags = v
            .get(key)
            .map(|f| f.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_DEV_WORKSPACE", |s, v, key| {
        s.dev_workspace = v.get(key);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_VENDOR_DIR", |s, v, key| {
        s.vendor_dir = v.get(key);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_TARGET_DIR", |s, v, key| {
        set(&mut s.target_dir, v.absolute(key)?);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S", |s, v, key| {
        s.build_timeout_s = v.number(key)?;
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", |s, v, key| {
        let valid = |raw: &str| build_size_bytes(raw).is_some();
        let what = "a size above zero: a whole number of bytes, or one with the suffix K, M or G";
        set(&mut s.build_rlimit_mem, v.checked(key, valid, what)?);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", |s, v, key| {
        if let Some(max) = v.number(key)? {
            s.max_builds = u32::try_from(max)
                .ok()
                .filter(|m| *m > 0)
                .ok_or_else(|| format!("{key}: '{max}' is not from 1 to 4294967295"))?;
        }
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_CPU_REQUEST", |s, v, key| {
        set(&mut s.resources.cpu_request, v.cpu(key)?);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_MEMORY_REQUEST", |s, v, key| {
        set(&mut s.resources.memory_request, v.memory(key)?);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", |s, v, key| {
        set(&mut s.resources.cpu_limit, v.cpu(key)?);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_MEMORY_LIMIT", |s, v, key| {
        set(&mut s.resources.memory_limit, v.memory(key)?);
        Ok(())
    }),
    // CLOACINA-T-1485: the caps of `[metadata.build]`.
    ("CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST", |s, v, key| {
        s.build_caps.cpu_request = v.cpu(key)?;
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", |s, v, key| {
        s.build_caps.cpu_limit = v.cpu(key)?;
        Ok(())
    }),
    (
        "CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST",
        |s, v, key| {
            s.build_caps.memory_request = v.memory(key)?;
            Ok(())
        },
    ),
    ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", |s, v, key| {
        s.build_caps.memory_limit = v.memory(key)?;
        Ok(())
    }),
    (
        "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S",
        |s, v, key| {
            s.build_caps.timeout_s = match v.number(key)? {
                Some(0) => return Err(format!("{key}: '0' is not above zero")),
                other => other,
            };
            Ok(())
        },
    ),
    // The check of the defaults against the caps.
    ("CLOACINA_TENANT_COMPILER_MAX_*", |s, _, key| {
        s.build_policy().map(|_| ()).map_err(|e| {
            format!(
                "{key}: {e}. A cap must be at least the default \
                 (CLOACINA_TENANT_COMPILER_CPU_REQUEST, _MEMORY_REQUEST, _CPU_LIMIT, \
                 _MEMORY_LIMIT, _BUILD_TIMEOUT_S), and a request at most its limit"
            )
        })
    }),
    ("CLOACINA_TENANT_COMPILER_CACHE_SIZE", |s, v, key| {
        set(&mut s.cache_size, v.get(key));
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_HARDENED", |s, v, key| {
        s.hardened = v.flag(key, true)?;
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_EGRESS", |s, v, key| {
        let choices = [
            ("internet", CrateEgress::Internet),
            ("all", CrateEgress::All),
            ("none", CrateEgress::None),
        ];
        let egress = v.choice(key, true, &choices, "internet, all or none")?;
        set(&mut s.crate_egress, egress);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_EGRESS_CIDRS", |s, v, key| {
        s.egress_cidrs = v.cidrs(key)?;
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_DATABASE_CIDRS", |s, v, key| {
        s.database_cidrs = v.cidrs(key)?;
        Ok(())
    }),
    ("CLOACINA_AGENT_NETWORK", |s, v, key| {
        s.docker_network = v.get(key);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_HOME_SIZE", |s, v, key| {
        set(&mut s.home_size, v.get(key));
        Ok(())
    }),
    // CLOACINA-T-1409: the build cache.
    ("CLOACINA_TENANT_COMPILER_CACHE", |s, v, key| {
        let choices = [
            ("none", CacheKind::None),
            ("volume", CacheKind::Volume),
            ("sccache", CacheKind::Sccache),
        ];
        set(
            &mut s.cache.kind,
            v.choice(key, true, &choices, "none, volume or sccache")?,
        );
        if s.cache.kind == CacheKind::Sccache {
            s.cache.sccache = Some(sccache_settings(&|k: &str| v.get(k))?);
        }
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE", |s, v, key| {
        let choices = [
            ("ReadWriteOnce", CacheAccessMode::ReadWriteOnce),
            ("ReadWriteMany", CacheAccessMode::ReadWriteMany),
        ];
        let mode = v.choice(key, false, &choices, "ReadWriteOnce or ReadWriteMany")?;
        set(&mut s.cache.access_mode, mode);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", |s, v, key| {
        let what = "a storage size above zero, for example 20Gi";
        set(
            &mut s.cache.size,
            v.checked(key, valid_storage_quantity, what)?,
        );
        Ok(())
    }),
    (
        "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
        |s, v, key| {
            let what = "a storage class name (lower-case letters, digits, '-' and '.')";
            s.cache.storage_class = v.checked(key, valid_storage_class, what)?;
            Ok(())
        },
    ),
    // CLOACINA-T-1117: the Python settings. The server checks them here, so
    // a value the compiler would refuse stops the server and not each build.
    ("CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS", |s, v, key| {
        let known = cloacina::cloacina_workflow_plugin::python_env::SUPPORTED_PLATFORMS;
        let value = v.get(key).unwrap_or_default();
        for platform in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if !known.contains(&platform) {
                let known = known.join(", ");
                return Err(format!("{key}: '{platform}' is not one of {known}"));
            }
            if !s.python.platforms.iter().any(|p| p == platform) {
                s.python.platforms.push(platform.to_string());
            }
        }
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_PYTHON_VERSION", |s, v, key| {
        let what = "major.minor, for example 3.11";
        s.python.version = v.checked(key, valid_python_version, what)?;
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL", |s, v, key| {
        s.python.index_url = v.get(key);
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR", |s, v, key| {
        s.python.wheel_dir = v.absolute(key)?;
        Ok(())
    }),
    ("CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE", |s, v, key| {
        s.python.offline = v.flag(key, false)?;
        Ok(())
    }),
    (
        "CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR",
        |s, v, key| {
            s.python.uv_cache_dir = v.absolute(key)?;
            Ok(())
        },
    ),
    ("CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE", |s, v, key| {
        set(&mut s.python.cache_size, v.get(key));
        Ok(())
    }),
    // A hardened pod starts with an empty `uv` cache: offline, only a wheel
    // folder in the image can hold the wheels.
    ("CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE", |s, _, key| {
        if s.python.offline && s.hardened && s.python.wheel_dir.is_none() {
            return Err(format!(
                "{key}: a hardened tenant compiler starts with an empty uv cache, so \
                 offline it needs CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR (a folder of \
                 wheels in the image)"
            ));
        }
        Ok(())
    }),
];

/// Whether `raw` is `address/prefix` with a prefix in range.
fn valid_cidr(raw: &str) -> bool {
    let Some((addr, prefix)) = raw.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match addr.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => prefix <= 32,
        Ok(std::net::IpAddr::V6(_)) => prefix <= 128,
        Err(_) => false,
    }
}

/// The port of a Postgres URL, or 5432 when the URL names no port.
pub fn database_port(url: &str) -> u16 {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    // An IPv6 host is in brackets: the port is after the closing one.
    let port = match host.rsplit_once(']') {
        Some((_, after)) => after.strip_prefix(':'),
        None => host.rsplit_once(':').map(|(_, p)| p),
    };
    port.and_then(|p| p.parse().ok()).unwrap_or(5432)
}

// ---------------------------------------------------------------------------
// Kubernetes
// ---------------------------------------------------------------------------

/// The kinds of object that the build side applies or deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KubeKind {
    Namespace,
    Secret,
    NetworkPolicy,
    /// Only for a delete: the compiler Deployment of an older server.
    Deployment,
}

/// The state of a build Job, from its conditions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobStatus {
    /// No `Complete` or `Failed` condition yet.
    Active,
    Complete,
    /// `reason`: the reason of the `Failed` condition (`DeadlineExceeded`,
    /// `PodFailurePolicy`, `BackoffLimitExceeded`).
    Failed {
        reason: Option<String>,
    },
}

/// A build Job, as the build side reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildJob {
    pub namespace: String,
    pub name: String,
    /// The `LABEL_TENANT` of the Job.
    pub tenant_id: String,
    /// The [`LABEL_BUILD`] of the Job: the id of the row, or [`MAINTENANCE`].
    pub build: String,
    pub status: JobStatus,
    /// The memory limit of the build container, as the Job spec has it
    /// (CLOACINA-T-1485): the package's own, or the default.
    pub memory_limit: Option<String>,
    /// `activeDeadlineSeconds` of the Job (CLOACINA-T-1485).
    pub deadline_s: Option<u64>,
}

/// How the container of a build pod ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodEnd {
    /// `terminated.reason`: `OOMKilled`, `Error`.
    pub reason: Option<String>,
    pub exit_code: Option<i32>,
}

/// The Kubernetes operations that the build side needs. It is a trait of its
/// own, apart from the `KubeOps` of the agents, so the two do not change
/// together.
#[async_trait]
pub trait CompilerKubeOps: Send + Sync {
    /// A server-side apply of one object. A namespace has an empty `namespace`.
    async fn apply(
        &self,
        kind: KubeKind,
        namespace: &str,
        name: &str,
        manifest: &serde_json::Value,
    ) -> Result<(), ActuatorError>;
    /// Deletes one object. An object that does not exist is not an error.
    async fn delete(
        &self,
        kind: KubeKind,
        namespace: &str,
        name: &str,
    ) -> Result<(), ActuatorError>;
    /// Merges `patch` into a Secret that exists. `Ok(false)`: there is no such
    /// Secret (or no such namespace), and the function makes none. This is not
    /// the same as [`Self::apply`], which makes the object when it does not exist.
    async fn patch_secret_if_present(
        &self,
        namespace: &str,
        name: &str,
        patch: &serde_json::Value,
    ) -> Result<bool, ActuatorError>;
    /// Makes a PersistentVolumeClaim when there is none of that name
    /// (CLOACINA-T-1117). The function does not change a claim that exists. Its
    /// storage class cannot change, and its data is the cache. `Ok(true)`: the
    /// function made the claim now.
    async fn ensure_claim(
        &self,
        namespace: &str,
        name: &str,
        manifest: &serde_json::Value,
    ) -> Result<bool, ActuatorError>;
    /// Deletes a PersistentVolumeClaim. A claim that does not exist is not an
    /// error.
    async fn delete_claim(&self, namespace: &str, name: &str) -> Result<(), ActuatorError>;
    /// Each build Job of each namespace: the Jobs with [`LABEL_BUILD`].
    async fn list_jobs(&self) -> Result<Vec<BuildJob>, ActuatorError>;
    /// Creates a Job.
    async fn create_job(
        &self,
        namespace: &str,
        manifest: &serde_json::Value,
    ) -> Result<(), ActuatorError>;
    /// Deletes a Job and its pods. A Job that does not exist is not an error.
    async fn delete_job(&self, namespace: &str, name: &str) -> Result<(), ActuatorError>;
    /// How the build container of the pod of the Job ended. `None`: no pod, or a
    /// pod whose container did not end.
    async fn pod_end(&self, namespace: &str, job: &str) -> Result<Option<PodEnd>, ActuatorError>;
}

/// The cache claim of one tenant (CLOACINA-T-1117). Pure.
pub fn compiler_cache_claim_manifest(
    namespace: &str,
    tenant_id: &str,
    cache: &BuildCacheSettings,
) -> serde_json::Value {
    let mut manifest = serde_json::json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": COMPILER_CACHE_CLAIM_NAME,
            "namespace": namespace,
            "labels": {
                LABEL_APP: COMPILER_NAME,
                LABEL_COMPONENT: "compiler",
                LABEL_MANAGED: "true",
                LABEL_TENANT: tenant_id,
            },
        },
        "spec": {
            "accessModes": [cache.access_mode.as_str()],
            "resources": { "requests": { "storage": cache.size } },
        },
    });
    if let Some(class) = &cache.storage_class {
        manifest["spec"]["storageClassName"] = serde_json::json!(class);
    }
    manifest
}

/// The tenant namespace manifest: the same object that the agent side
/// applies.
fn namespace_manifest(namespace: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": { "name": namespace, "labels": { LABEL_MANAGED: "true" } }
    })
}

/// The Secret with the database URL of the compiler.
pub fn database_secret_manifest(namespace: &str, database_url: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": COMPILER_SECRET_NAME,
            "namespace": namespace,
            "labels": { LABEL_MANAGED: "true" },
        },
        "type": "Opaque",
        "stringData": { COMPILER_SECRET_KEY: database_url },
    })
}

/// The Secret with the extra CA certificates of the server (CLOACINA-T-1398).
/// It is the same object that the agent side writes.
pub fn extra_ca_secret_manifest(namespace: &str, pem: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": super::kubernetes::EXTRA_CA_SECRET_NAME,
            "namespace": namespace,
            "labels": { LABEL_MANAGED: "true" },
        },
        "type": "Opaque",
        "stringData": { super::kubernetes::EXTRA_CA_SECRET_KEY: pem },
    })
}

/// The Secret with the object storage keys of the build cache `sccache`
/// (CLOACINA-T-1411). It is a copy of the keys that the server read at start.
pub fn sccache_secret_manifest(namespace: &str, sccache: &SccacheSettings) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": SCCACHE_SECRET_NAME,
            "namespace": namespace,
            "labels": { LABEL_MANAGED: "true" },
        },
        "type": "Opaque",
        "stringData": {
            SCCACHE_SECRET_ACCESS_KEY_ID: sccache.access_key_id,
            SCCACHE_SECRET_SECRET_ACCESS_KEY: sccache.secret_access_key,
        },
    })
}

/// The patch that writes an empty value over the keys of
/// [`SCCACHE_SECRET_NAME`] when the tenant goes (CLOACINA-T-1411). The server
/// has no right to delete Secrets.
pub fn empty_sccache_secret_patch() -> serde_json::Value {
    serde_json::json!({
        "stringData": { SCCACHE_SECRET_ACCESS_KEY_ID: "", SCCACHE_SECRET_SECRET_ACCESS_KEY: "" }
    })
}

/// The Python package index URL of the server for the builds of
/// `tenant_id`. Only the tenant `public` gets it (CLOACINA-T-1483, REQ-001).
/// Another tenant sets its own index as a package source.
fn server_python_index<'a>(settings: &'a CompilerSettings, tenant_id: &str) -> Option<&'a str> {
    settings
        .python
        .index_url
        .as_deref()
        .filter(|_| tenant_id == crate::package_sources::PUBLIC_TENANT)
}

/// The Secret that a running tenant compiler reads. It holds the database URL
/// of the build role (CLOACINA-T-1063). The Python index URL is in the
/// package sources Secret, for the fetch container only (CLOACINA-T-1484).
/// The empty value here clears the copy that an older server wrote
/// (CLOACINA-T-1117).
pub fn compiler_secret_manifest(namespace: &str, database_url: &str) -> serde_json::Value {
    let mut secret = database_secret_manifest(namespace, database_url);
    secret["stringData"][COMPILER_SECRET_INDEX_KEY] = serde_json::json!("");
    secret
}

/// The patch that writes an empty value over the database URL and the index
/// URL of the Secret (CLOACINA-T-1105, CLOACINA-T-1117). This is how the
/// server takes the credentials away when the tenant goes. The server has no
/// right to delete Secrets. The patch writes each key, and does not leave a
/// key out. A patch changes a Secret that exists, and makes none.
pub fn empty_database_secret_patch() -> serde_json::Value {
    serde_json::json!({ "stringData": { COMPILER_SECRET_KEY: "", COMPILER_SECRET_INDEX_KEY: "" } })
}

/// The `activeDeadlineSeconds` of a build Job: the build timeout and
/// [`JOB_DEADLINE_MARGIN_S`]. `timeout_s`: the timeout of the build, or `None`
/// for the default of the compiler.
fn job_deadline_s(timeout_s: Option<u64>) -> u64 {
    timeout_s.unwrap_or(DEFAULT_BUILD_TIMEOUT_S) + JOB_DEADLINE_MARGIN_S
}

/// The name of the Job of a build.
pub fn build_job_name(run: &BuildRun) -> String {
    match run {
        BuildRun::Package { id, .. } => format!("{BUILD_JOB_PREFIX}{id}"),
        BuildRun::Maintenance { .. } => format!(
            "{BUILD_JOB_PREFIX}{MAINTENANCE}-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ),
    }
}

/// The Job of one build (CLOACINA-T-1409). Pure.
///
/// The Job has one pod, and never restarts it: `backoffLimit: 0`. A
/// `podFailurePolicy` fails the Job on a non-zero exit of the compiler. The
/// policy does not count a pod lost to a node drain or an eviction, and
/// Kubernetes makes a new pod. The deadline is the backstop of the build
/// timeout of the compiler. The server deletes the Job after it reads its
/// end, and the TTL is a backstop.
///
/// The Job has no probes. Nothing connects to the compiler, because it binds
/// no listener in a one-shot mode. The row shows whether it works.
///
/// `build`: the resources, the timeout and the address space limit of this
/// build: the defaults, or the values of the package (CLOACINA-T-1485).
pub fn build_job_manifest(
    namespace: &str,
    tenant_id: &str,
    run: &BuildRun,
    settings: &CompilerSettings,
    build: &BuildResources,
) -> serde_json::Value {
    let on_volume = settings.uses_cache_claim();
    let r = &build.resources;
    let mut env = vec![serde_json::json!({
        // From the Secret, never on the command line: an argument is in the
        // pod spec and in /proc/<pid>/cmdline.
        "name": "DATABASE_URL",
        "valueFrom": {
            "secretKeyRef": { "name": COMPILER_SECRET_NAME, "key": COMPILER_SECRET_KEY }
        }
    })];
    // The Python index URL is not here: the fetch container reads it from the
    // package sources Secret (CLOACINA-T-1484).
    if settings.cache.sccache.is_some() {
        // CLOACINA-T-1411: the object storage keys, from the tenant's copy of
        // the Secret, never in the pod spec.
        for (name, key) in [
            ("AWS_ACCESS_KEY_ID", SCCACHE_SECRET_ACCESS_KEY_ID),
            ("AWS_SECRET_ACCESS_KEY", SCCACHE_SECRET_SECRET_ACCESS_KEY),
        ] {
            env.push(serde_json::json!({
                "name": name,
                "valueFrom": { "secretKeyRef": { "name": SCCACHE_SECRET_NAME, "key": key } }
            }));
        }
    }
    // So cargo does not start one rustc for each CPU of the node.
    let jobs = cpus_rounded_up(&r.cpu_limit).unwrap_or(1);
    let plain = settings
        .plain_env(on_volume)
        .into_iter()
        .chain(unpack_limit_env())
        .chain([("CARGO_BUILD_JOBS".to_string(), jobs.to_string())])
        .chain(settings.sccache_env(tenant_id));
    for (name, value) in plain {
        env.push(serde_json::json!({ "name": name, "value": value }));
    }

    let build_label = match run {
        BuildRun::Package { id, .. } => id.to_string(),
        BuildRun::Maintenance { .. } => MAINTENANCE.to_string(),
    };
    let labels = serde_json::json!({
        LABEL_APP: COMPILER_NAME,
        LABEL_COMPONENT: "compiler",
        LABEL_MANAGED: "true",
        LABEL_TENANT: tenant_id,
        LABEL_BUILD: build_label,
    });
    let deadline = job_deadline_s(build.timeout_s);

    let mut manifest = serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": build_job_name(run),
            "namespace": namespace,
            "labels": labels,
        },
        "spec": {
            "backoffLimit": 0,
            "activeDeadlineSeconds": deadline,
            "ttlSecondsAfterFinished": JOB_TTL_S,
            "podFailurePolicy": {
                "rules": [
                    {
                        "action": "Ignore",
                        // `status` is written: the typed Job of the client
                        // sends an empty one when it is left out.
                        "onPodConditions": [{ "type": "DisruptionTarget", "status": "True" }],
                    },
                    {
                        "action": "FailJob",
                        "onExitCodes": {
                            "containerName": COMPILER_NAME,
                            "operator": "NotIn",
                            "values": [0],
                        },
                    },
                ],
            },
            "template": {
                "metadata": { "labels": labels },
                "spec": {
                    "restartPolicy": "Never",
                    // The compiler never calls the Kubernetes API, and build
                    // code could read a mounted token.
                    "automountServiceAccountToken": false,
                    "containers": [{
                        "name": COMPILER_NAME,
                        "image": settings.image,
                        "args": settings.build_args(tenant_id, run, on_volume, build),
                        "env": env,
                        "resources": {
                            "requests": { "cpu": r.cpu_request, "memory": r.memory_request },
                            "limits": { "cpu": r.cpu_limit, "memory": r.memory_limit },
                        },
                    }],
                }
            }
        }
    });

    let pod = &mut manifest["spec"]["template"]["spec"];
    if settings.hardened {
        pod["securityContext"] = serde_json::json!({
            "runAsNonRoot": true,
            "runAsUser": COMPILER_RUN_AS,
            "runAsGroup": COMPILER_RUN_AS,
            "fsGroup": COMPILER_RUN_AS,
            "seccompProfile": { "type": "RuntimeDefault" },
        });
        pod["containers"][0]["securityContext"] = serde_json::json!({
            "allowPrivilegeEscalation": false,
            "readOnlyRootFilesystem": true,
            "capabilities": { "drop": ["ALL"] },
        });
        // A build writes: the unpacked source, the logs and the Python
        // vendoring folders (home), cargo's registry and git checkouts (cargo
        // home), the build output (target), scratch files (/tmp) and the
        // wheels uv downloads (uv cache, CLOACINA-T-1117). With a read-only
        // root each is a volume.
        if on_volume {
            // The three caches are folders of the tenant's claim. The home
            // and /tmp stay emptyDirs: they hold one build's files.
            pod["containers"][0]["volumeMounts"] = serde_json::json!([
                { "name": "home", "mountPath": HOME_DIR },
                { "name": "tmp", "mountPath": "/tmp" },
                { "name": "cache", "mountPath": CACHE_DIR },
            ]);
            pod["volumes"] = serde_json::json!([
                { "name": "home", "emptyDir": { "sizeLimit": settings.home_size } },
                { "name": "tmp", "emptyDir": { "sizeLimit": "1Gi" } },
                {
                    "name": "cache",
                    "persistentVolumeClaim": { "claimName": COMPILER_CACHE_CLAIM_NAME }
                },
            ]);
            // A claim that one node mounts at a time: the tenant's build
            // pods go to one node. The first matches its own term, so it is
            // placed freely.
            if settings.cache.access_mode == CacheAccessMode::ReadWriteOnce {
                pod["affinity"] = serde_json::json!({
                    "podAffinity": {
                        "requiredDuringSchedulingIgnoredDuringExecution": [{
                            "labelSelector": {
                                "matchLabels": { LABEL_APP: COMPILER_NAME, LABEL_TENANT: tenant_id }
                            },
                            "topologyKey": "kubernetes.io/hostname",
                        }]
                    }
                });
            }
        } else {
            pod["containers"][0]["volumeMounts"] = serde_json::json!([
                { "name": "home", "mountPath": HOME_DIR },
                { "name": "cargo-home", "mountPath": CARGO_HOME_DIR },
                { "name": "target", "mountPath": settings.target_dir },
                { "name": "tmp", "mountPath": "/tmp" },
                { "name": "uv-cache", "mountPath": UV_CACHE_DIR },
            ]);
            pod["volumes"] = serde_json::json!([
                { "name": "home", "emptyDir": { "sizeLimit": settings.home_size } },
                { "name": "cargo-home", "emptyDir": { "sizeLimit": settings.cache_size } },
                { "name": "target", "emptyDir": { "sizeLimit": settings.cache_size } },
                { "name": "tmp", "emptyDir": { "sizeLimit": "1Gi" } },
                { "name": "uv-cache", "emptyDir": { "sizeLimit": settings.python.cache_size } },
            ]);
        }
        // CLOACINA-T-1496: a maintenance build too, so a rebuild from kept
        // source reaches the tenant's private sources.
        add_fetch_container(pod);
    }
    // CLOACINA-T-1398: the extra CA bundle, for the WASM providers the
    // describe step loads. CLOACINA-T-1497: the fetch container gets it too,
    // for git, cargo and uv.
    if settings.extra_ca_bundle.is_some() {
        super::kubernetes::add_extra_ca_bundle(pod);
    }
    manifest
}

/// CLOACINA-T-1484: split the build of a package in two containers. The
/// init container `fetch` mounts the package sources Secrets and a private
/// folder in memory, and downloads the crates and the wheels
/// (`--fetch-only`). The build container then runs the code of the package
/// with no Secret of the sources and no private folder (`--fetch-dir`). The
/// credentials are not in its environment and not on its file system. The
/// two share the home (the hand-off) and the caches.
///
/// A maintenance build gets the same split (CLOACINA-T-1496): its fetch
/// downloads the crates of each package that the interface pass may rebuild.
///
/// Both Secrets are optional, so the server needs no right to read them.
/// The fetch reads the operator's Secret when it exists, in place of the
/// server's. `pod` is the pod spec of a hardened build. After this function,
/// [`super::kubernetes::add_extra_ca_bundle`] mounts the extra CA file in
/// both containers.
fn add_fetch_container(pod: &mut serde_json::Value) {
    use crate::package_sources::{
        OPERATOR_PACKAGE_SOURCES_SECRET_NAME, PACKAGE_SOURCES_SECRET_NAME,
    };

    let build = &pod["containers"][0];
    let mut fetch = build.clone();
    fetch["name"] = serde_json::json!(FETCH_CONTAINER_NAME);
    // The fetch builds nothing: no build cache keys.
    if let Some(env) = fetch["env"].as_array_mut() {
        env.retain(|e| {
            let name = e["name"].as_str().unwrap_or_default();
            !(name.starts_with("SCCACHE_")
                || name.starts_with("AWS_")
                || name == "RUSTC_WRAPPER"
                || name == "CLOACINA_COMPILER_SCCACHE")
        });
    }
    let mut args = build["args"].as_array().cloned().unwrap_or_default();
    for flag in [
        "--fetch-only",
        "--fetch-dir",
        FETCH_DIR,
        "--fetch-private-dir",
        FETCH_PRIVATE_DIR,
    ] {
        args.push(serde_json::json!(flag));
    }
    // The operator's first: the first folder with files wins.
    let secrets = [
        OPERATOR_PACKAGE_SOURCES_SECRET_NAME,
        PACKAGE_SOURCES_SECRET_NAME,
    ];
    for secret in secrets {
        args.push(serde_json::json!("--package-sources"));
        args.push(serde_json::json!(format!("{PACKAGE_SOURCES_DIR}/{secret}")));
    }
    fetch["args"] = serde_json::json!(args);
    if let Some(mounts) = fetch["volumeMounts"].as_array_mut() {
        mounts.push(serde_json::json!({ "name": "fetch-private", "mountPath": FETCH_PRIVATE_DIR }));
        for secret in secrets {
            mounts.push(serde_json::json!({
                "name": secret,
                "mountPath": format!("{PACKAGE_SOURCES_DIR}/{secret}"),
                "readOnly": true,
            }));
        }
    }
    if let Some(volumes) = pod["volumes"].as_array_mut() {
        volumes.push(serde_json::json!({
            "name": "fetch-private",
            "emptyDir": { "medium": "Memory", "sizeLimit": "16Mi" },
        }));
        for secret in secrets {
            volumes.push(serde_json::json!({
                "name": secret,
                // 0440: the owner and the pod's group (fsGroup) read it.
                "secret": { "secretName": secret, "optional": true, "defaultMode": 0o440 },
            }));
        }
    }
    pod["initContainers"] = serde_json::json!([fetch]);
    if let Some(args) = pod["containers"][0]["args"].as_array_mut() {
        args.push(serde_json::json!("--fetch-dir"));
        args.push(serde_json::json!(FETCH_DIR));
    }
}

/// The end of a failed Job, as the row records it.
fn job_failure(job: &BuildJob, pod: Option<&PodEnd>, settings: &CompilerSettings) -> BuildState {
    let condition = match &job.status {
        JobStatus::Failed { reason } => reason.as_deref(),
        _ => None,
    };
    if condition == Some("DeadlineExceeded") {
        // CLOACINA-T-1485: the deadline of this Job, which can be the
        // package's own.
        let deadline = job
            .deadline_s
            .unwrap_or_else(|| job_deadline_s(settings.build_timeout_s));
        return BuildState::Failed {
            kind: FailureKind::Deadline,
            detail: format!("DeadlineExceeded: the Job ran longer than {deadline} s"),
        };
    }
    match pod {
        Some(PodEnd { reason, exit_code }) => {
            let reason = reason.as_deref().unwrap_or("Error");
            let exit =
                exit_code.map_or_else(|| "no exit code".to_string(), |c| format!("exit {c}"));
            if reason == "OOMKilled" {
                BuildState::Failed {
                    kind: FailureKind::Oom,
                    detail: format!(
                        "OOMKilled ({exit}), memory limit {}",
                        job.memory_limit
                            .as_deref()
                            .unwrap_or(&settings.resources.memory_limit)
                    ),
                }
            } else {
                BuildState::Failed {
                    kind: FailureKind::Exit,
                    detail: format!("{reason} ({exit})"),
                }
            }
        }
        None => BuildState::Failed {
            kind: FailureKind::Exit,
            detail: condition.unwrap_or("the Job failed").to_string(),
        },
    }
}

/// The `NetworkPolicy` of the compiler pods of a tenant. Pure.
///
/// - Ingress: none. Nothing connects to a compiler.
/// - Egress: DNS; the database port; and crates, by
///   [`CompilerSettings::crate_egress`] and
///   [`CompilerSettings::egress_cidrs`].
///
/// The policy selects only the compiler pods. Policies add up, so the pods
/// also get what the agent policy of the tenant allows (DNS and the server).
pub fn compiler_network_policy_manifest(
    namespace: &str,
    dns_namespace: &str,
    settings: &CompilerSettings,
) -> serde_json::Value {
    let ip_blocks = |cidrs: &[String]| -> Vec<serde_json::Value> {
        cidrs
            .iter()
            .map(|c| serde_json::json!({ "ipBlock": { "cidr": c } }))
            .collect()
    };

    let mut egress = vec![serde_json::json!({
        "to": [{
            "namespaceSelector": {
                "matchLabels": { "kubernetes.io/metadata.name": dns_namespace }
            }
        }],
        "ports": [
            { "protocol": "UDP", "port": 53 },
            { "protocol": "TCP", "port": 53 },
        ],
    })];

    // The database. A NetworkPolicy cannot name a host, so without CIDRs the
    // rule is the port alone, to every destination.
    let mut database = serde_json::json!({
        "ports": [{ "protocol": "TCP", "port": database_port(&settings.database_url) }],
    });
    if !settings.database_cidrs.is_empty() {
        database["to"] = ip_blocks(&settings.database_cidrs).into();
    }
    egress.push(database);

    match settings.crate_egress {
        CrateEgress::Internet => egress.push(serde_json::json!({
            "to": [{ "ipBlock": { "cidr": "0.0.0.0/0", "except": NOT_INTERNET } }],
            "ports": [{ "protocol": "TCP", "port": 443 }],
        })),
        // An empty rule allows every destination and port.
        CrateEgress::All => egress.push(serde_json::json!({})),
        CrateEgress::None => {}
    }
    if !settings.egress_cidrs.is_empty() {
        egress.push(serde_json::json!({ "to": ip_blocks(&settings.egress_cidrs) }));
    }

    serde_json::json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": COMPILER_NAME,
            "namespace": namespace,
            "labels": { LABEL_MANAGED: "true" },
        },
        "spec": {
            "podSelector": { "matchLabels": { LABEL_APP: COMPILER_NAME } },
            "policyTypes": ["Ingress", "Egress"],
            "ingress": [],
            "egress": egress,
        }
    })
}

/// The build side of the Kubernetes actuator: one Job for each build, in the
/// namespace of the tenant.
pub struct KubeBuilds {
    ops: Arc<dyn CompilerKubeOps>,
    settings: CompilerSettings,
    /// Whether to write the NetworkPolicy of the compiler
    /// (`CLOACINA_FLEET_NETWORK_POLICY`, the switch of the agents).
    network_policy: bool,
    dns_namespace: String,
    /// Gives the password of the build role (CLOACINA-T-1063).
    credentials: Arc<dyn BuildCredentials>,
    /// Reads the tenant's package sources (CLOACINA-T-1483).
    sources: Arc<dyn PackageSourceReader>,
}

impl KubeBuilds {
    pub fn new(
        ops: Arc<dyn CompilerKubeOps>,
        settings: CompilerSettings,
        network_policy: bool,
        dns_namespace: String,
        credentials: Arc<dyn BuildCredentials>,
        sources: Arc<dyn PackageSourceReader>,
    ) -> Self {
        Self {
            ops,
            settings,
            network_policy,
            dns_namespace,
            credentials,
            sources,
        }
    }

    pub fn max_builds(&self) -> u32 {
        self.settings.max_builds
    }

    /// Each build Job, with the end of each Job that ended.
    pub async fn list(&self) -> Result<Vec<LiveBuild>, ActuatorError> {
        let mut out = Vec::new();
        for job in self.ops.list_jobs().await? {
            let package_id = if job.build == MAINTENANCE {
                None
            } else {
                match job.build.parse::<Uuid>() {
                    Ok(id) => Some(id),
                    Err(_) => {
                        warn!(namespace = %job.namespace, job = %job.name, "build Job with a build label that is not a row id; left as it is");
                        continue;
                    }
                }
            };
            let state = match &job.status {
                JobStatus::Active => BuildState::Running,
                JobStatus::Complete => BuildState::Succeeded,
                JobStatus::Failed { .. } => {
                    let pod = self.ops.pod_end(&job.namespace, &job.name).await?;
                    job_failure(&job, pod.as_ref(), &self.settings)
                }
            };
            out.push(LiveBuild {
                tenant_id: job.tenant_id,
                name: job.name,
                package_id,
                state,
            });
        }
        Ok(out)
    }

    /// Starts one build. It applies the namespace, the package sources, the
    /// Secret, the policy and the claim, then the Job. The Secret gets a new
    /// password when the tenant has no live build. The Secret and the policy
    /// come before the Job. The pod needs the Secret to start, and must not
    /// run without the policy.
    ///
    /// For a package whose `[metadata.build]` is over a cap now, the start
    /// makes nothing and returns [`ActuatorError::BuildRefused`]
    /// (CLOACINA-T-1485).
    // Cognitive complexity 32 (limit 25): CLOACINA-T-1563 splits this function.
    #[allow(clippy::cognitive_complexity)]
    pub async fn start(&self, start: &BuildStart) -> Result<(), ActuatorError> {
        let build = match &start.run {
            BuildRun::Package { limits, .. } => self
                .settings
                .build_resources(limits)
                .map_err(ActuatorError::BuildRefused)?,
            BuildRun::Maintenance { limits } => self.settings.maintenance_build_resources(limits),
        };
        let tenant_id = start.tenant_id.as_str();
        let namespace = tenant_namespace(tenant_id);
        self.ops
            .apply(
                KubeKind::Namespace,
                "",
                &namespace,
                &namespace_manifest(&namespace),
            )
            .await?;
        // CLOACINA-T-1398: the server's extra CA bundle, which the pod
        // mounts.
        if let Some(pem) = &self.settings.extra_ca_bundle {
            self.ops
                .apply(
                    KubeKind::Secret,
                    &namespace,
                    super::kubernetes::EXTRA_CA_SECRET_NAME,
                    &extra_ca_secret_manifest(&namespace, pem),
                )
                .await?;
        }
        // CLOACINA-T-1411: the object storage keys of the build cache, which
        // the pod reads.
        if let Some(sccache) = &self.settings.cache.sccache {
            self.ops
                .apply(
                    KubeKind::Secret,
                    &namespace,
                    SCCACHE_SECRET_NAME,
                    &sccache_secret_manifest(&namespace, sccache),
                )
                .await?;
        }
        // CLOACINA-T-1483: the tenant's package sources, as they are now,
        // for the fetch step of the build. Written before each build, so a
        // change through the API reaches the next build.
        let sources = self.sources.sources(tenant_id).await?;
        let data = crate::package_sources::secret_data(
            tenant_id,
            &sources,
            server_python_index(&self.settings, tenant_id),
        );
        self.ops
            .apply(
                KubeKind::Secret,
                &namespace,
                crate::package_sources::PACKAGE_SOURCES_SECRET_NAME,
                &crate::package_sources::secret_manifest(&namespace, &data),
            )
            .await?;
        // CLOACINA-T-1063: a new password only when no build of the tenant
        // lives; the live ones keep reading the Secret they started with.
        if start.new_credential {
            let credential = self.credentials.issue(tenant_id).await?;
            let url = build_role_url(&self.settings.database_url, &credential)?;
            self.ops
                .apply(
                    KubeKind::Secret,
                    &namespace,
                    COMPILER_SECRET_NAME,
                    &compiler_secret_manifest(&namespace, &url),
                )
                .await?;
            info!(tenant = %tenant_id, namespace = %namespace, role = %credential.role, "builds: new build role password written to its Secret");
        }
        if self.network_policy {
            self.ops
                .apply(
                    KubeKind::NetworkPolicy,
                    &namespace,
                    COMPILER_NAME,
                    &compiler_network_policy_manifest(
                        &namespace,
                        &self.dns_namespace,
                        &self.settings,
                    ),
                )
                .await?;
        }
        // CLOACINA-T-1117: the cache claim, before the pod that mounts it.
        // Made once; kept between builds.
        if self.settings.uses_cache_claim() {
            let made = self
                .ops
                .ensure_claim(
                    &namespace,
                    COMPILER_CACHE_CLAIM_NAME,
                    &compiler_cache_claim_manifest(&namespace, tenant_id, &self.settings.cache),
                )
                .await?;
            if made {
                info!(tenant = %tenant_id, namespace = %namespace, "builds: cache claim made");
            }
        }
        self.ops
            .create_job(
                &namespace,
                &build_job_manifest(&namespace, tenant_id, &start.run, &self.settings, &build),
            )
            .await
    }

    pub async fn delete(&self, build: &LiveBuild) -> Result<(), ActuatorError> {
        self.ops
            .delete_job(&tenant_namespace(&build.tenant_id), &build.name)
            .await
    }

    /// Deletes the compiler Deployment of an older server.
    pub async fn remove_old(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        self.ops
            .delete(
                KubeKind::Deployment,
                &tenant_namespace(tenant_id),
                COMPILER_NAME,
            )
            .await
    }

    /// Removes what the actuator made for the builds of a tenant: its Jobs, the
    /// NetworkPolicy, the cache claim, and the database URL in the Secret.
    /// The package sources go too.
    /// Idempotent: each call does each step, whatever an earlier call left.
    pub async fn remove(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        let namespace = tenant_namespace(tenant_id);
        for job in self.ops.list_jobs().await? {
            if job.namespace == namespace {
                self.ops.delete_job(&namespace, &job.name).await?;
            }
        }
        self.ops
            .delete(KubeKind::NetworkPolicy, &namespace, COMPILER_NAME)
            .await?;
        // CLOACINA-T-1117: the cache claim goes with the tenant, whatever the
        // setting is now. Absent is fine.
        self.ops
            .delete_claim(&namespace, COMPILER_CACHE_CLAIM_NAME)
            .await?;
        // CLOACINA-T-1411: the object storage keys too, whatever the setting
        // is now.
        self.ops
            .patch_secret_if_present(
                &namespace,
                SCCACHE_SECRET_NAME,
                &empty_sccache_secret_patch(),
            )
            .await?;
        // CLOACINA-T-1483: the package sources and their credentials too.
        self.ops
            .patch_secret_if_present(
                &namespace,
                crate::package_sources::PACKAGE_SOURCES_SECRET_NAME,
                &crate::package_sources::empty_secret_patch(),
            )
            .await?;
        // CLOACINA-T-1105: the Secret is emptied whenever it exists. A patch,
        // so that a tenant that never had a build gets no namespace and no
        // Secret now.
        let emptied = self
            .ops
            .patch_secret_if_present(
                &namespace,
                COMPILER_SECRET_NAME,
                &empty_database_secret_patch(),
            )
            .await?;
        if emptied {
            info!(tenant = %tenant_id, namespace = %namespace, "tenant builds removed (kubernetes)");
        }
        Ok(())
    }
}

mod kube_api {
    //! [`CompilerKubeOps`] on the real Kubernetes API, with the client of the
    //! agent side.

    use async_trait::async_trait;
    use k8s_openapi::api::apps::v1::Deployment;
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::{
        ContainerStatus, Namespace, PersistentVolumeClaim, Pod, Secret,
    };
    use k8s_openapi::api::networking::v1::NetworkPolicy;
    use kube::Api;
    use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, PropagationPolicy};

    use super::super::ActuatorError;
    use super::super::kubernetes::KubeApiOps;
    use super::{
        BuildJob, COMPILER_NAME, CompilerKubeOps, FETCH_CONTAINER_NAME, JobStatus, KubeKind,
        LABEL_BUILD, LABEL_TENANT, PodEnd,
    };

    fn failed(what: &str, e: impl std::fmt::Display) -> ActuatorError {
        ActuatorError::Substrate(format!("compiler {what} failed: {e}"))
    }

    /// For a delete, an object that does not exist is not an error.
    fn deleted<T>(what: &str, result: Result<T, kube::Error>) -> Result<(), ActuatorError> {
        match result {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(failed(what, e)),
        }
    }

    /// The memory limit of the build container of a Job (CLOACINA-T-1485).
    fn job_memory_limit(job: &Job) -> Option<String> {
        job.spec
            .as_ref()?
            .template
            .spec
            .as_ref()?
            .containers
            .iter()
            .find(|c| c.name == COMPILER_NAME)?
            .resources
            .as_ref()?
            .limits
            .as_ref()?
            .get("memory")
            .map(|q| q.0.clone())
    }

    /// The state of a Job from its terminal conditions.
    pub(super) fn job_status(job: &Job) -> JobStatus {
        let conditions = job
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .map(Vec::as_slice)
            .unwrap_or_default();
        for c in conditions.iter().filter(|c| c.status == "True") {
            match c.type_.as_str() {
                "Complete" => return JobStatus::Complete,
                "Failed" => {
                    return JobStatus::Failed {
                        reason: c.reason.clone(),
                    };
                }
                _ => {}
            }
        }
        JobStatus::Active
    }

    #[async_trait]
    impl CompilerKubeOps for KubeApiOps {
        async fn apply(
            &self,
            kind: KubeKind,
            namespace: &str,
            name: &str,
            manifest: &serde_json::Value,
        ) -> Result<(), ActuatorError> {
            let params = Self::apply_params();
            let patch = Patch::Apply(manifest);
            let client = self.client.clone();
            match kind {
                KubeKind::Namespace => Api::<Namespace>::all(client)
                    .patch(name, &params, &patch)
                    .await
                    .map(|_| ())
                    .map_err(|e| failed("namespace apply", e)),
                KubeKind::Secret => Api::<Secret>::namespaced(client, namespace)
                    .patch(name, &params, &patch)
                    .await
                    .map(|_| ())
                    .map_err(|e| failed("secret apply", e)),
                KubeKind::NetworkPolicy => Api::<NetworkPolicy>::namespaced(client, namespace)
                    .patch(name, &params, &patch)
                    .await
                    .map(|_| ())
                    .map_err(|e| failed("network policy apply", e)),
                // The server has no right to patch Deployments of the build
                // side, and never does.
                KubeKind::Deployment => Err(ActuatorError::Substrate(
                    "the build side applies no deployment".to_string(),
                )),
            }
        }

        async fn delete(
            &self,
            kind: KubeKind,
            namespace: &str,
            name: &str,
        ) -> Result<(), ActuatorError> {
            let params = DeleteParams::default();
            let client = self.client.clone();
            match kind {
                KubeKind::Deployment => deleted(
                    "deployment delete",
                    Api::<Deployment>::namespaced(client, namespace)
                        .delete(name, &params)
                        .await,
                ),
                KubeKind::NetworkPolicy => deleted(
                    "network policy delete",
                    Api::<NetworkPolicy>::namespaced(client, namespace)
                        .delete(name, &params)
                        .await,
                ),
                // The server has no right to delete these, and never does.
                KubeKind::Namespace | KubeKind::Secret => Err(ActuatorError::Substrate(
                    "the build side deletes no namespace and no secret".to_string(),
                )),
            }
        }

        async fn patch_secret_if_present(
            &self,
            namespace: &str,
            name: &str,
            patch: &serde_json::Value,
        ) -> Result<bool, ActuatorError> {
            // A merge patch, not an apply: it changes a Secret that exists and
            // answers 404 for one that does not. It needs the `patch` verb
            // only; the server has no `get` on Secrets.
            let result = Api::<Secret>::namespaced(self.client.clone(), namespace)
                .patch(name, &PatchParams::default(), &Patch::Merge(patch))
                .await;
            match result {
                Ok(_) => Ok(true),
                Err(kube::Error::Api(e)) if e.code == 404 => Ok(false),
                Err(e) => Err(failed("secret patch", e)),
            }
        }

        async fn ensure_claim(
            &self,
            namespace: &str,
            name: &str,
            manifest: &serde_json::Value,
        ) -> Result<bool, ActuatorError> {
            // `get` then `create`: no `patch` on claims, so a claim that
            // exists is never changed (its storage class cannot be).
            let api = Api::<PersistentVolumeClaim>::namespaced(self.client.clone(), namespace);
            if api
                .get_opt(name)
                .await
                .map_err(|e| failed("claim read", e))?
                .is_some()
            {
                return Ok(false);
            }
            let claim: PersistentVolumeClaim = serde_json::from_value(manifest.clone())
                .map_err(|e| failed("claim manifest", e))?;
            match api.create(&PostParams::default(), &claim).await {
                Ok(_) => Ok(true),
                // Made by another replica between the read and the create.
                Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                Err(e) => Err(failed("claim create", e)),
            }
        }

        async fn delete_claim(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
            deleted(
                "claim delete",
                Api::<PersistentVolumeClaim>::namespaced(self.client.clone(), namespace)
                    .delete(name, &DeleteParams::default())
                    .await,
            )
        }

        async fn list_jobs(&self) -> Result<Vec<BuildJob>, ActuatorError> {
            let params = ListParams::default().labels(LABEL_BUILD);
            let jobs = Api::<Job>::all(self.client.clone())
                .list(&params)
                .await
                .map_err(|e| failed("job list", e))?;
            Ok(jobs
                .items
                .iter()
                .filter_map(|job| {
                    let labels = job.metadata.labels.as_ref()?;
                    Some(BuildJob {
                        namespace: job.metadata.namespace.clone()?,
                        name: job.metadata.name.clone()?,
                        tenant_id: labels.get(LABEL_TENANT)?.clone(),
                        build: labels.get(LABEL_BUILD)?.clone(),
                        status: job_status(job),
                        memory_limit: job_memory_limit(job),
                        deadline_s: job
                            .spec
                            .as_ref()
                            .and_then(|s| s.active_deadline_seconds)
                            .and_then(|d| u64::try_from(d).ok()),
                    })
                })
                .collect())
        }

        async fn create_job(
            &self,
            namespace: &str,
            manifest: &serde_json::Value,
        ) -> Result<(), ActuatorError> {
            let job: Job =
                serde_json::from_value(manifest.clone()).map_err(|e| failed("job manifest", e))?;
            Api::<Job>::namespaced(self.client.clone(), namespace)
                .create(&PostParams::default(), &job)
                .await
                .map(|_| ())
                .map_err(|e| failed("job create", e))
        }

        async fn delete_job(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
            // Background: the pods go with the Job.
            let params = DeleteParams {
                propagation_policy: Some(PropagationPolicy::Background),
                ..DeleteParams::default()
            };
            deleted(
                "job delete",
                Api::<Job>::namespaced(self.client.clone(), namespace)
                    .delete(name, &params)
                    .await,
            )
        }

        async fn pod_end(
            &self,
            namespace: &str,
            job: &str,
        ) -> Result<Option<PodEnd>, ActuatorError> {
            let params = ListParams::default().labels(&format!("job-name={job}"));
            let pods = Api::<Pod>::namespaced(self.client.clone(), namespace)
                .list(&params)
                .await
                .map_err(|e| failed("pod list", e))?;
            // The last pod that ended: a pod lost to a node drain is not
            // counted, and the Job made a new one.
            Ok(pods
                .items
                .iter()
                .filter_map(|pod| {
                    let status = pod.status.as_ref()?;
                    let ended = |statuses: Option<&Vec<ContainerStatus>>, name: &str| {
                        statuses?
                            .iter()
                            .find(|c| c.name == name)?
                            .state
                            .as_ref()?
                            .terminated
                            .clone()
                    };
                    // The build container; else a fetch container that
                    // failed, when the build container never ran
                    // (CLOACINA-T-1484).
                    let terminated = ended(status.container_statuses.as_ref(), COMPILER_NAME)
                        .or_else(|| {
                            ended(
                                status.init_container_statuses.as_ref(),
                                FETCH_CONTAINER_NAME,
                            )
                            .filter(|t| t.exit_code != 0)
                        })?;
                    Some((
                        terminated.finished_at,
                        PodEnd {
                            reason: terminated.reason,
                            exit_code: Some(terminated.exit_code),
                        },
                    ))
                })
                .max_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, end)| end))
        }
    }
}

// ---------------------------------------------------------------------------
// Docker
// ---------------------------------------------------------------------------

/// All that the build side needs to start one build container.
#[derive(Clone)]
pub struct CompilerContainer {
    pub tenant_id: String,
    /// The [`DOCKER_LABEL_BUILD_ID`]: the id of the row, or [`MAINTENANCE`].
    pub build_id: String,
    pub image: String,
    pub args: Vec<String>,
    /// `NAME=value` pairs. They hold the database URL, so they never go to a log.
    pub env: Vec<String>,
    pub network: Option<String>,
    /// A named volume and its mount path: the cache of the tenant.
    pub volume: Option<(String, String)>,
    /// The pids limit of the container (`--pids-limit`): the processes and
    /// threads of one build (CLOACINA-T-1498).
    pub pids_limit: i64,
}

/// The pids limit of a build container on Docker (CLOACINA-T-1498): the
/// limit of one build. The compiler's `RLIMIT_NPROC` counts every task of the
/// uid on the host, so it cannot be the limit of one build.
pub const DOCKER_BUILD_PIDS_LIMIT: i64 = 4096;

/// A compiler container, as the build side reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildContainer {
    pub id: String,
    pub tenant_id: String,
    /// The [`DOCKER_LABEL_BUILD_ID`]. `None`: the long-running compiler of an
    /// older server.
    pub build_id: Option<String>,
    pub running: bool,
}

/// How a container that does not run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerEnd {
    pub exit_code: i64,
    pub oom_killed: bool,
}

/// The Docker Engine operations that the build side needs.
#[async_trait]
pub trait CompilerContainerOps: Send + Sync {
    /// Each compiler container of each tenant, running or not.
    async fn list_containers(&self) -> Result<Vec<BuildContainer>, ActuatorError>;
    /// How a container that does not run ended.
    async fn container_end(&self, id: &str) -> Result<ContainerEnd, ActuatorError>;
    /// Creates and starts one build container. The container stays when it ends,
    /// because the build pass reads its end first.
    async fn start_container(&self, spec: CompilerContainer) -> Result<(), ActuatorError>;
    /// Stops and removes a container. A container that does not exist is not an
    /// error.
    async fn remove_container(&self, id: &str) -> Result<(), ActuatorError>;
}

/// The name of the cache volume of a tenant on Docker.
pub fn docker_cache_volume(tenant_id: &str) -> String {
    format!("{COMPILER_CACHE_CLAIM_NAME}-{tenant_id}")
}

/// The build side of the Docker actuator (CLOACINA-T-1410): one container for
/// each build, under the caps of the build pass. Of the settings, it applies
/// the image, the arguments, the database URL, the Python settings, the
/// network and the cache kind. Each container has the pids limit
/// [`DOCKER_BUILD_PIDS_LIMIT`]. The other resources, the hardening and the
/// NetworkPolicy have no counterpart here.
pub struct DockerBuilds {
    ops: Arc<dyn CompilerContainerOps>,
    settings: CompilerSettings,
    /// Gives the password of the build role (CLOACINA-T-1063).
    credentials: Arc<dyn BuildCredentials>,
    /// The build role URL of each tenant, while its builds use it. Docker has no
    /// Secret. A build that starts while another build runs gets the same URL.
    urls: Mutex<HashMap<String, String>>,
}

impl DockerBuilds {
    pub fn new(
        ops: Arc<dyn CompilerContainerOps>,
        settings: CompilerSettings,
        credentials: Arc<dyn BuildCredentials>,
    ) -> Self {
        Self {
            ops,
            settings,
            credentials,
            urls: Mutex::new(HashMap::new()),
        }
    }

    pub fn max_builds(&self) -> u32 {
        self.settings.max_builds
    }

    /// The container of one build. It connects with `database_url`, the URL of
    /// the build role.
    pub fn container(
        &self,
        tenant_id: &str,
        run: &BuildRun,
        database_url: &str,
    ) -> CompilerContainer {
        // The image's own filesystem is used: the hardened paths are volumes
        // of the Kubernetes pod only.
        let plain = CompilerSettings {
            hardened: false,
            ..self.settings.clone()
        };
        let on_volume = plain.cache.kind == CacheKind::Volume;
        let mut env = vec![format!("DATABASE_URL={database_url}")];
        // CLOACINA-T-1117: next to the database URL, in the environment only.
        if let Some(url) = &plain.python.index_url {
            env.push(format!("CLOACINA_COMPILER_PYTHON_INDEX_URL={url}"));
        }
        // CLOACINA-T-1411: the object storage keys, in the environment only,
        // as the database URL.
        if let Some(sccache) = &plain.cache.sccache {
            env.push(format!("AWS_ACCESS_KEY_ID={}", sccache.access_key_id));
            env.push(format!(
                "AWS_SECRET_ACCESS_KEY={}",
                sccache.secret_access_key
            ));
        }
        env.extend(
            plain
                .plain_env(on_volume)
                .into_iter()
                .chain(unpack_limit_env())
                .chain(plain.sccache_env(tenant_id))
                .map(|(k, v)| format!("{k}={v}")),
        );
        CompilerContainer {
            tenant_id: tenant_id.to_string(),
            build_id: match run {
                BuildRun::Package { id, .. } => id.to_string(),
                BuildRun::Maintenance { .. } => MAINTENANCE.to_string(),
            },
            image: plain.image.clone(),
            // The Docker actuator builds with the defaults: it does not read
            // `[metadata.build]` (CLOACINA-T-1485).
            args: plain.build_args(tenant_id, run, on_volume, &plain.default_build_resources()),
            env,
            network: plain.docker_network.clone(),
            volume: on_volume.then(|| (docker_cache_volume(tenant_id), CACHE_DIR.to_string())),
            pids_limit: DOCKER_BUILD_PIDS_LIMIT,
        }
    }

    /// Each build container, with the end of each container that ended.
    pub async fn list(&self) -> Result<Vec<LiveBuild>, ActuatorError> {
        let mut out = Vec::new();
        for c in self.ops.list_containers().await? {
            let Some(build) = c.build_id else {
                // The long-running compiler of an older server: not a build.
                continue;
            };
            let package_id = if build == MAINTENANCE {
                None
            } else {
                match build.parse::<Uuid>() {
                    Ok(id) => Some(id),
                    Err(_) => {
                        warn!(container = %c.id, "build container with a build id that is not a row id; left as it is");
                        continue;
                    }
                }
            };
            let state = if c.running {
                BuildState::Running
            } else {
                let end = self.ops.container_end(&c.id).await?;
                if end.oom_killed {
                    BuildState::Failed {
                        kind: FailureKind::Oom,
                        detail: format!("OOMKilled (exit {})", end.exit_code),
                    }
                } else if end.exit_code != 0 {
                    BuildState::Failed {
                        kind: FailureKind::Exit,
                        detail: format!("exit {}", end.exit_code),
                    }
                } else {
                    BuildState::Succeeded
                }
            };
            out.push(LiveBuild {
                tenant_id: c.tenant_id,
                name: c.id,
                package_id,
                state,
            });
        }
        Ok(out)
    }

    /// Starts one build container. The build role gets a new password when the
    /// tenant has no live build. It also gets one when this server has no URL for
    /// the tenant, for example after a restart of the server.
    pub async fn start(&self, start: &BuildStart) -> Result<(), ActuatorError> {
        let tenant_id = start.tenant_id.as_str();
        let known = self.urls.lock().unwrap().get(tenant_id).cloned();
        let url = match known {
            Some(url) if !start.new_credential => url,
            _ => {
                let credential = self.credentials.issue(tenant_id).await?;
                let url = build_role_url(&self.settings.database_url, &credential)?;
                self.urls
                    .lock()
                    .unwrap()
                    .insert(tenant_id.to_string(), url.clone());
                info!(tenant = %tenant_id, role = %credential.role, "builds: new build role password (docker)");
                url
            }
        };
        debug!(
            tenant = %tenant_id,
            "docker actuator ignores the build's resources, hardening and network policy: they \
             have no Docker counterpart here"
        );
        self.ops
            .start_container(self.container(tenant_id, &start.run, &url))
            .await
    }

    pub async fn delete(&self, build: &LiveBuild) -> Result<(), ActuatorError> {
        self.ops.remove_container(&build.name).await
    }

    /// Stops the long-running compiler containers of an older server: the
    /// containers with no [`DOCKER_LABEL_BUILD_ID`].
    pub async fn remove_old(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        let old: Vec<String> = self
            .ops
            .list_containers()
            .await?
            .into_iter()
            .filter(|c| c.tenant_id == tenant_id && c.build_id.is_none())
            .map(|c| c.id)
            .collect();
        for id in &old {
            self.ops.remove_container(id).await?;
        }
        if !old.is_empty() {
            info!(tenant = %tenant_id, stopped = old.len(), "builds: compiler containers of an older server stopped (docker)");
        }
        Ok(())
    }

    /// Stops and removes each compiler container of the tenant.
    pub async fn remove(&self, tenant_id: &str) -> Result<(), ActuatorError> {
        for c in self.ops.list_containers().await? {
            if c.tenant_id == tenant_id {
                self.ops.remove_container(&c.id).await?;
            }
        }
        self.urls.lock().unwrap().remove(tenant_id);
        Ok(())
    }
}

mod docker_api {
    //! [`CompilerContainerOps`] on the Docker Engine API, with the client of the
    //! agent side.

    use std::collections::HashMap;

    use async_trait::async_trait;
    use bollard::models::{ContainerCreateBody, HostConfig};
    use bollard::query_parameters::{
        CreateContainerOptionsBuilder, InspectContainerOptions, ListContainersOptionsBuilder,
        RemoveContainerOptionsBuilder, StartContainerOptions, StopContainerOptions,
    };
    use uuid::Uuid;

    use super::super::ActuatorError;
    use super::super::docker::BollardOps;
    use super::{
        BuildContainer, CompilerContainer, CompilerContainerOps, ContainerEnd,
        DOCKER_LABEL_BUILD_ID, DOCKER_LABEL_COMPILER, DOCKER_LABEL_TENANT,
    };

    fn failed(what: &str, e: impl std::fmt::Display) -> ActuatorError {
        ActuatorError::Substrate(format!("compiler {what} failed: {e}"))
    }

    #[async_trait]
    impl CompilerContainerOps for BollardOps {
        async fn list_containers(&self) -> Result<Vec<BuildContainer>, ActuatorError> {
            let mut filters: HashMap<String, Vec<String>> = HashMap::new();
            filters.insert(
                "label".to_string(),
                vec![format!("{DOCKER_LABEL_COMPILER}=true")],
            );
            // Stopped ones too: the pass reads how a build ended.
            let options = ListContainersOptionsBuilder::default()
                .all(true)
                .filters(&filters)
                .build();
            let found = self
                .docker
                .list_containers(Some(options))
                .await
                .map_err(|e| failed("list_containers", e))?;
            Ok(found
                .into_iter()
                .filter_map(|c| {
                    let labels = c.labels.unwrap_or_default();
                    Some(BuildContainer {
                        id: c.id?,
                        tenant_id: labels.get(DOCKER_LABEL_TENANT)?.clone(),
                        build_id: labels.get(DOCKER_LABEL_BUILD_ID).cloned(),
                        running: c.state.is_some_and(|s| s.to_string() == "running"),
                    })
                })
                .collect())
        }

        async fn container_end(&self, id: &str) -> Result<ContainerEnd, ActuatorError> {
            let inspected = self
                .docker
                .inspect_container(id, None::<InspectContainerOptions>)
                .await
                .map_err(|e| failed("inspect_container", e))?;
            let state = inspected.state.unwrap_or_default();
            Ok(ContainerEnd {
                exit_code: state.exit_code.unwrap_or(-1),
                oom_killed: state.oom_killed.unwrap_or(false),
            })
        }

        async fn start_container(&self, spec: CompilerContainer) -> Result<(), ActuatorError> {
            let mut labels: HashMap<String, String> = HashMap::new();
            labels.insert(DOCKER_LABEL_COMPILER.to_string(), "true".to_string());
            labels.insert(DOCKER_LABEL_TENANT.to_string(), spec.tenant_id.clone());
            labels.insert(DOCKER_LABEL_BUILD_ID.to_string(), spec.build_id.clone());
            let host_config = HostConfig {
                network_mode: spec.network.clone(),
                binds: spec
                    .volume
                    .as_ref()
                    .map(|(name, path)| vec![format!("{name}:{path}")]),
                pids_limit: Some(spec.pids_limit),
                // Not auto-removed: the pass reads the end first.
                ..Default::default()
            };
            let body = ContainerCreateBody {
                image: Some(spec.image.clone()),
                cmd: Some(spec.args.clone()),
                env: Some(spec.env.clone()),
                labels: Some(labels),
                host_config: Some(host_config),
                ..Default::default()
            };
            let name = format!("cloacina-build-{}", Uuid::new_v4());
            let options = CreateContainerOptionsBuilder::default().name(&name).build();
            let created = self
                .docker
                .create_container(Some(options), body)
                .await
                .map_err(|e| failed("create_container", e))?;
            if let Err(e) = self
                .docker
                .start_container(&created.id, None::<StartContainerOptions>)
                .await
            {
                // A container that never ran is not a build: remove it, so
                // the pass does not read it as one that ended.
                let options = RemoveContainerOptionsBuilder::default().force(true).build();
                let _ = self
                    .docker
                    .remove_container(&created.id, Some(options))
                    .await;
                return Err(failed("start_container", e));
            }
            Ok(())
        }

        async fn remove_container(&self, id: &str) -> Result<(), ActuatorError> {
            // A container that stopped by itself is still removed below.
            let _ = self
                .docker
                .stop_container(id, None::<StopContainerOptions>)
                .await;
            let options = RemoveContainerOptionsBuilder::default().force(true).build();
            match self.docker.remove_container(id, Some(options)).await {
                Ok(()) => Ok(()),
                Err(bollard::errors::Error::DockerResponseServerError {
                    status_code: 404, ..
                }) => Ok(()),
                Err(e) => Err(failed("remove_container", e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Applied = (KubeKind, String, String, serde_json::Value);

    const URL: &str = "postgres://cloacina:s3cret@db.example:6432/cloacina";
    const ID: &str = "6f1c1d4e-2b0a-4c33-9d7e-0b6a5a1f2c3d";

    /// A fake [`CompilerKubeOps`]: Jobs, a Secret, claims, and a record of each
    /// call.
    #[derive(Default)]
    struct FakeKube {
        /// The database URL in the Secret. `None`: no Secret.
        secret: Mutex<Option<String>>,
        applied: Mutex<Vec<Applied>>,
        deleted: Mutex<Vec<(KubeKind, String, String)>>,
        /// The patches to a Secret that exists.
        patches: Mutex<Vec<serde_json::Value>>,
        /// The claims that exist: `(namespace, name)` to the manifest.
        claims: Mutex<Vec<(String, String, serde_json::Value)>>,
        claims_made: Mutex<u32>,
        claim_deletes: Mutex<u32>,
        /// The Jobs that exist.
        jobs: Mutex<Vec<BuildJob>>,
        /// The manifests of the Jobs that the build side made.
        created: Mutex<Vec<serde_json::Value>>,
        deleted_jobs: Mutex<Vec<(String, String)>>,
        /// How the pod of a Job ended, by Job name.
        pod_ends: Mutex<HashMap<String, PodEnd>>,
    }

    impl FakeKube {
        fn applied_kinds(&self) -> Vec<KubeKind> {
            self.applied.lock().unwrap().iter().map(|a| a.0).collect()
        }
        fn job(&self, tenant: &str, build: &str, status: JobStatus) {
            self.jobs.lock().unwrap().push(BuildJob {
                namespace: tenant_namespace(tenant),
                name: format!("{BUILD_JOB_PREFIX}{build}"),
                tenant_id: tenant.to_string(),
                build: build.to_string(),
                status,
                memory_limit: None,
                deadline_s: None,
            });
        }
    }

    #[async_trait]
    impl CompilerKubeOps for FakeKube {
        async fn apply(
            &self,
            kind: KubeKind,
            namespace: &str,
            name: &str,
            manifest: &serde_json::Value,
        ) -> Result<(), ActuatorError> {
            self.applied.lock().unwrap().push((
                kind,
                namespace.to_string(),
                name.to_string(),
                manifest.clone(),
            ));
            if kind == KubeKind::Secret && name == COMPILER_SECRET_NAME {
                // An apply makes the Secret when it is absent.
                let value = manifest["stringData"][COMPILER_SECRET_KEY]
                    .as_str()
                    .unwrap_or_default();
                *self.secret.lock().unwrap() = Some(value.to_string());
            }
            Ok(())
        }
        async fn delete(
            &self,
            kind: KubeKind,
            namespace: &str,
            name: &str,
        ) -> Result<(), ActuatorError> {
            self.deleted
                .lock()
                .unwrap()
                .push((kind, namespace.to_string(), name.to_string()));
            Ok(())
        }
        async fn patch_secret_if_present(
            &self,
            _namespace: &str,
            _name: &str,
            patch: &serde_json::Value,
        ) -> Result<bool, ActuatorError> {
            let mut secret = self.secret.lock().unwrap();
            match secret.as_mut() {
                // A patch makes nothing.
                None => Ok(false),
                Some(value) => {
                    if let Some(new) = patch["stringData"][COMPILER_SECRET_KEY].as_str() {
                        *value = new.to_string();
                    }
                    self.patches.lock().unwrap().push(patch.clone());
                    Ok(true)
                }
            }
        }
        async fn ensure_claim(
            &self,
            namespace: &str,
            name: &str,
            manifest: &serde_json::Value,
        ) -> Result<bool, ActuatorError> {
            let mut claims = self.claims.lock().unwrap();
            if claims.iter().any(|c| c.0 == namespace && c.1 == name) {
                return Ok(false);
            }
            claims.push((namespace.to_string(), name.to_string(), manifest.clone()));
            *self.claims_made.lock().unwrap() += 1;
            Ok(true)
        }
        async fn delete_claim(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
            *self.claim_deletes.lock().unwrap() += 1;
            self.claims
                .lock()
                .unwrap()
                .retain(|c| !(c.0 == namespace && c.1 == name));
            Ok(())
        }
        async fn list_jobs(&self) -> Result<Vec<BuildJob>, ActuatorError> {
            Ok(self.jobs.lock().unwrap().clone())
        }
        async fn create_job(
            &self,
            namespace: &str,
            manifest: &serde_json::Value,
        ) -> Result<(), ActuatorError> {
            self.created.lock().unwrap().push(manifest.clone());
            let labels = &manifest["metadata"]["labels"];
            self.jobs.lock().unwrap().push(
                BuildJob {
                    namespace: namespace.to_string(),
                    name: manifest["metadata"]["name"].as_str().unwrap().to_string(),
                    tenant_id: labels[LABEL_TENANT].as_str().unwrap().to_string(),
                    build: labels[LABEL_BUILD].as_str().unwrap().to_string(),
                    status: JobStatus::Active,
                    memory_limit:
                        manifest["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]
                            ["memory"]
                            .as_str()
                            .map(str::to_string),
                    deadline_s: manifest["spec"]["activeDeadlineSeconds"].as_u64(),
                },
            );
            Ok(())
        }
        async fn delete_job(&self, namespace: &str, name: &str) -> Result<(), ActuatorError> {
            self.deleted_jobs
                .lock()
                .unwrap()
                .push((namespace.to_string(), name.to_string()));
            self.jobs
                .lock()
                .unwrap()
                .retain(|j| !(j.namespace == namespace && j.name == name));
            Ok(())
        }
        async fn pod_end(
            &self,
            _namespace: &str,
            job: &str,
        ) -> Result<Option<PodEnd>, ActuatorError> {
            Ok(self.pod_ends.lock().unwrap().get(job).cloned())
        }
    }

    /// A fake [`BuildCredentials`]: `<tenant>$build` and a numbered password.
    #[derive(Default)]
    struct FakeCredentials {
        issued: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl BuildCredentials for FakeCredentials {
        async fn issue(
            &self,
            tenant_id: &str,
        ) -> Result<cloacina::database::BuildCredential, ActuatorError> {
            let mut issued = self.issued.lock().unwrap();
            issued.push(tenant_id.to_string());
            Ok(cloacina::database::BuildCredential {
                role: cloacina::database::build_role_name(tenant_id),
                password: format!("buildpw{}", issued.len()),
            })
        }
    }

    fn settings() -> CompilerSettings {
        CompilerSettings::with_database_url(URL)
    }

    fn package() -> BuildRun {
        BuildRun::Package {
            id: ID.parse().unwrap(),
            name: "acme_etl".to_string(),
            limits: BuildLimits::default(),
        }
    }

    fn job(s: &CompilerSettings) -> serde_json::Value {
        build_job_manifest(
            "cloacina-tenant-acme",
            "acme",
            &package(),
            s,
            &s.default_build_resources(),
        )
    }

    fn builds(ops: Arc<FakeKube>, settings: CompilerSettings) -> KubeBuilds {
        builds_with(ops, settings, Arc::new(FakeCredentials::default()))
    }

    fn builds_with(
        ops: Arc<FakeKube>,
        settings: CompilerSettings,
        credentials: Arc<FakeCredentials>,
    ) -> KubeBuilds {
        KubeBuilds::new(
            ops,
            settings,
            true,
            "kube-system".to_string(),
            credentials,
            Arc::new(FakeSources::default()),
        )
    }

    /// Fake [`PackageSourceReader`] (CLOACINA-T-1483): the sources of each
    /// tenant, or an error for every tenant.
    #[derive(Default)]
    struct FakeSources {
        by_tenant: HashMap<String, Vec<crate::package_sources::PackageSource>>,
        fail: bool,
    }

    #[async_trait]
    impl PackageSourceReader for FakeSources {
        async fn sources(
            &self,
            tenant_id: &str,
        ) -> Result<Vec<crate::package_sources::PackageSource>, ActuatorError> {
            if self.fail {
                return Err(ActuatorError::Substrate(
                    "the credential of package source 'corp-git' does not decrypt".to_string(),
                ));
            }
            Ok(self.by_tenant.get(tenant_id).cloned().unwrap_or_default())
        }
    }

    fn start(tenant: &str, run: BuildRun, new_credential: bool) -> BuildStart {
        BuildStart {
            tenant_id: tenant.to_string(),
            run,
            new_credential,
        }
    }

    fn args_of(m: &serde_json::Value) -> Vec<String> {
        m["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_string())
            .collect()
    }

    fn pair(args: &[String], flag: &str) -> String {
        let i = args.iter().position(|a| a == flag).expect(flag);
        args[i + 1].clone()
    }

    fn env_of(m: &serde_json::Value) -> Vec<serde_json::Value> {
        m["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn env_value(m: &serde_json::Value, name: &str) -> serde_json::Value {
        env_of(m)
            .into_iter()
            .find(|e| e["name"] == name)
            .map(|e| e["value"].clone())
            .unwrap_or_else(|| panic!("no env {name}"))
    }

    fn mounts_of(m: &serde_json::Value) -> Vec<(String, String)> {
        m["spec"]["template"]["spec"]["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["name"].as_str().unwrap().to_string(),
                    v["mountPath"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    // -- the Job (CLOACINA-T-1409) --------------------------------------------

    /// The Job of one build: one pod, no retry, a node loss that does not count,
    /// and the deadline and the TTL as backstops.
    #[test]
    fn the_job_runs_one_build_once() {
        let m = job(&settings());
        assert_eq!(m["apiVersion"], "batch/v1");
        assert_eq!(m["kind"], "Job");
        assert_eq!(m["metadata"]["name"], format!("cloacina-build-{ID}"));
        assert_eq!(m["metadata"]["namespace"], "cloacina-tenant-acme");
        let labels = &m["metadata"]["labels"];
        assert_eq!(labels["cloacina.tenant"], "acme");
        assert_eq!(labels["cloacina.build"], ID);
        assert_eq!(labels["app.kubernetes.io/name"], "cloacina-compiler");
        assert_eq!(m["spec"]["template"]["metadata"]["labels"], *labels);

        let spec = &m["spec"];
        assert_eq!(spec["backoffLimit"], 0);
        assert_eq!(spec["ttlSecondsAfterFinished"], 3600);
        // The compiler's default build timeout, 600 s, and 420 s more.
        assert_eq!(spec["activeDeadlineSeconds"], 1020);
        assert_eq!(
            spec["podFailurePolicy"],
            serde_json::json!({ "rules": [
                { "action": "Ignore", "onPodConditions": [{ "type": "DisruptionTarget", "status": "True" }] },
                { "action": "FailJob", "onExitCodes": {
                    "containerName": "cloacina-compiler", "operator": "NotIn", "values": [0] } },
            ]})
        );
        let pod = &spec["template"]["spec"];
        assert_eq!(pod["restartPolicy"], "Never");
        assert_eq!(pod["automountServiceAccountToken"], false);

        let mut s = settings();
        s.build_timeout_s = Some(1800);
        assert_eq!(job(&s)["spec"]["activeDeadlineSeconds"], 2220);

        // The manifest is a Job the API reads: no field is lost.
        let typed: k8s_openapi::api::batch::v1::Job = serde_json::from_value(m.clone()).unwrap();
        let back = serde_json::to_value(&typed).unwrap();
        assert_eq!(back, m);
        for cache in [CacheKind::None, CacheKind::Volume] {
            let mut s = settings();
            s.cache.kind = cache;
            s.python.index_url = Some("https://pypi.example.com/simple".to_string());
            s.extra_ca_bundle = Some("PEM".to_string());
            let m = job(&s);
            let typed: k8s_openapi::api::batch::v1::Job =
                serde_json::from_value(m.clone()).unwrap();
            assert_eq!(serde_json::to_value(&typed).unwrap(), m, "{cache:?}");
        }
    }

    #[test]
    fn the_job_pod_has_the_build_resources_and_cargo_jobs() {
        let m = job(&settings());
        let container = &m["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(
            container["resources"],
            serde_json::json!({
                "requests": { "cpu": "1", "memory": "4Gi" },
                "limits": { "cpu": "2", "memory": "6Gi" },
            })
        );
        assert_eq!(env_value(&m, "CARGO_BUILD_JOBS"), "2");
        let args = args_of(&m);
        assert_eq!(pair(&args, "--build-rlimit-mem"), "8G");
        assert_eq!(pair(&args, "--build-id"), ID);
        assert_eq!(pair(&args, "--tenant-schema"), "acme");
        // A one-shot build binds nothing and polls nothing.
        assert!(
            !args
                .iter()
                .any(|a| a == "--bind" || a == "--poll-interval-ms")
        );

        let mut s = settings();
        s.resources.cpu_limit = "1500m".to_string();
        assert_eq!(env_value(&job(&s), "CARGO_BUILD_JOBS"), "2");
        s.resources.cpu_limit = "0.5".to_string();
        assert_eq!(env_value(&job(&s), "CARGO_BUILD_JOBS"), "1");
    }

    #[test]
    fn a_maintenance_job_runs_the_maintenance_mode() {
        let m = build_job_manifest(
            "ns",
            "acme",
            &BuildRun::Maintenance { limits: vec![] },
            &settings(),
            &settings().default_build_resources(),
        );
        let name = m["metadata"]["name"].as_str().unwrap();
        assert!(name.starts_with("cloacina-build-maintenance-"), "{name}");
        assert!(name.len() <= 63);
        assert_eq!(m["metadata"]["labels"]["cloacina.build"], "maintenance");
        let args = args_of(&m);
        assert_eq!(args[0], "--maintenance");
        assert!(!args.iter().any(|a| a == "--build-id"));
        // Two maintenance Jobs do not share a name.
        let other = build_job_manifest(
            "ns",
            "acme",
            &BuildRun::Maintenance { limits: vec![] },
            &settings(),
            &settings().default_build_resources(),
        );
        assert_ne!(m["metadata"]["name"], other["metadata"]["name"]);
    }

    #[test]
    fn the_job_is_the_tenants_build_and_hardened() {
        let mut s = settings();
        s.cache.kind = CacheKind::None;
        s.image = "registry.example/cloacina-compiler:1.2.3".to_string();
        s.cargo_flags = vec!["build".to_string(), "--lib".to_string()];
        s.build_timeout_s = Some(900);
        s.vendor_dir = Some("/opt/vendor".to_string());
        let m = job(&s);

        let pod = &m["spec"]["template"]["spec"];
        assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
        assert_eq!(pod["securityContext"]["runAsUser"], 10001);
        assert_eq!(
            pod["securityContext"]["seccompProfile"]["type"],
            "RuntimeDefault"
        );
        let container = &pod["containers"][0];
        assert_eq!(
            container["image"],
            "registry.example/cloacina-compiler:1.2.3"
        );
        let sc = &container["securityContext"];
        assert_eq!(sc["allowPrivilegeEscalation"], false);
        assert_eq!(sc["readOnlyRootFilesystem"], true);
        assert_eq!(sc["capabilities"]["drop"][0], "ALL");

        let args = args_of(&m);
        assert_eq!(pair(&args, "--cargo-target-dir"), "/workspace/target");
        assert_eq!(pair(&args, "--home"), "/var/cloacina/home");
        assert_eq!(pair(&args, "--build-timeout-s"), "900");
        assert!(args.contains(&"--cargo-flags-replace=build".to_string()));
        assert!(args.contains(&"--cargo-flags-replace=--lib".to_string()));
        assert_eq!(env_value(&m, "CLOACINA_COMPILER_VENDOR_DIR"), "/opt/vendor");
    }

    /// CLOACINA-T-1409: the cache `none` puts the cargo home, the target directory
    /// and the uv cache on emptyDirs.
    #[test]
    fn cache_none_puts_the_three_caches_on_empty_dirs() {
        let mut s = settings();
        s.cache.kind = CacheKind::None;
        assert!(!s.uses_cache_claim());
        let m = job(&s);
        assert_eq!(
            mounts_of(&m),
            [
                ("home", "/var/cloacina/home"),
                ("cargo-home", "/var/cloacina/cargo"),
                ("target", "/workspace/target"),
                ("tmp", "/tmp"),
                ("uv-cache", "/var/cloacina/uv-cache"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        let pod = &m["spec"]["template"]["spec"];
        let volumes = pod["volumes"].as_array().unwrap();
        // The five of the build, then the three of the fetch container
        // (CLOACINA-T-1484).
        assert_eq!(volumes.len(), 8);
        assert!(volumes[..5].iter().all(|v| v.get("emptyDir").is_some()));
        assert_eq!(volumes[2]["emptyDir"]["sizeLimit"], "8Gi");
        assert!(pod.get("affinity").is_none());
        assert_eq!(env_value(&m, "CARGO_HOME"), "/var/cloacina/cargo");
        assert_eq!(
            env_value(&m, "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR"),
            "/var/cloacina/uv-cache"
        );
    }

    /// CLOACINA-T-1409: the cache `volume` (the default) mounts the claim, with a
    /// target folder for each package name. With ReadWriteOnce, the build pods of
    /// a tenant go to one node.
    #[test]
    fn cache_volume_mounts_the_claim_with_a_target_folder_per_package() {
        let s = settings();
        assert_eq!(s.cache.kind, CacheKind::Volume);
        assert!(s.uses_cache_claim());
        let m = job(&s);
        assert_eq!(
            mounts_of(&m),
            [
                ("home", "/var/cloacina/home"),
                ("tmp", "/tmp"),
                ("cache", "/var/cloacina/cache"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        let pod = &m["spec"]["template"]["spec"];
        assert_eq!(
            pod["volumes"][2]["persistentVolumeClaim"]["claimName"],
            COMPILER_CACHE_CLAIM_NAME
        );
        let args = args_of(&m);
        assert_eq!(
            pair(&args, "--cargo-target-dir"),
            "/var/cloacina/cache/target/acme_etl"
        );
        assert_eq!(env_value(&m, "CARGO_HOME"), "/var/cloacina/cache/cargo");
        assert_eq!(
            env_value(&m, "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR"),
            "/var/cloacina/cache/uv"
        );
        assert_eq!(
            pod["affinity"],
            serde_json::json!({ "podAffinity": {
                "requiredDuringSchedulingIgnoredDuringExecution": [{
                    "labelSelector": { "matchLabels": {
                        "app.kubernetes.io/name": "cloacina-compiler",
                        "cloacina.tenant": "acme",
                    } },
                    "topologyKey": "kubernetes.io/hostname",
                }]
            } })
        );

        // A name with other characters still gives one folder.
        let odd = BuildRun::Package {
            id: ID.parse().unwrap(),
            name: "../a b".to_string(),
            limits: BuildLimits::default(),
        };
        let args = s.build_args("acme", &odd, true, &s.default_build_resources());
        assert_eq!(
            pair(&args, "--cargo-target-dir"),
            "/var/cloacina/cache/target/.._a_b"
        );

        // ReadWriteMany: no affinity.
        let mut many = settings();
        many.cache.access_mode = CacheAccessMode::ReadWriteMany;
        assert!(
            job(&many)["spec"]["template"]["spec"]
                .get("affinity")
                .is_none()
        );
        let claim = compiler_cache_claim_manifest("ns", "acme", &many.cache);
        assert_eq!(
            claim["spec"]["accessModes"],
            serde_json::json!(["ReadWriteMany"])
        );
    }

    #[test]
    fn the_claim_manifest_uses_the_default_class_unless_one_is_set() {
        let claim = compiler_cache_claim_manifest(
            "cloacina-tenant-acme",
            "acme",
            &BuildCacheSettings::default(),
        );
        assert_eq!(claim["kind"], "PersistentVolumeClaim");
        assert_eq!(claim["metadata"]["name"], COMPILER_CACHE_CLAIM_NAME);
        assert_eq!(claim["metadata"]["labels"]["cloacina.tenant"], "acme");
        assert_eq!(
            claim["spec"]["accessModes"],
            serde_json::json!(["ReadWriteOnce"])
        );
        assert_eq!(claim["spec"]["resources"]["requests"]["storage"], "20Gi");
        assert!(claim["spec"].get("storageClassName").is_none());

        let claim = compiler_cache_claim_manifest(
            "ns",
            "acme",
            &BuildCacheSettings {
                size: "50Gi".to_string(),
                storage_class: Some("fast-ssd".to_string()),
                ..BuildCacheSettings::default()
            },
        );
        assert_eq!(claim["spec"]["storageClassName"], "fast-ssd");
        assert_eq!(claim["spec"]["resources"]["requests"]["storage"], "50Gi");
    }

    #[test]
    fn an_unhardened_job_uses_the_image_as_it_is() {
        let mut s = settings();
        s.hardened = false;
        assert!(!s.uses_cache_claim());
        let m = job(&s);
        let pod = &m["spec"]["template"]["spec"];
        assert!(pod.get("securityContext").is_none());
        assert!(pod.get("volumes").is_none());
        assert!(pod.get("affinity").is_none());
        assert!(pod["containers"][0].get("volumeMounts").is_none());
        assert!(!args_of(&m).iter().any(|a| a == "--home"));
        assert_eq!(
            pair(&args_of(&m), "--cargo-target-dir"),
            "/workspace/target"
        );
        // The token stays out either way.
        assert_eq!(pod["automountServiceAccountToken"], false);
    }

    /// CLOACINA-T-1398: with the extra CA certificates of the server, the build
    /// pod mounts the Secret, and the variable names the file. This applies with
    /// and without hardening.
    #[test]
    fn the_build_pod_mounts_the_extra_ca_bundle_only_when_set() {
        let has_env = |m: &serde_json::Value| {
            env_of(m).iter().any(|e| {
                e["name"] == "CLOACINA_EXTRA_CA_BUNDLE"
                    && e["value"] == "/etc/cloacina/extra-ca/ca-bundle.pem"
            })
        };
        let has_mount = |m: &serde_json::Value| {
            let pod = &m["spec"]["template"]["spec"];
            pod["volumes"].as_array().is_some_and(|v| {
                v.iter()
                    .any(|v| v["secret"]["secretName"] == "cloacina-extra-ca-bundle")
            })
        };
        let plain = job(&settings());
        assert!(!has_env(&plain) && !has_mount(&plain));
        for hardened in [true, false] {
            let s = CompilerSettings {
                hardened,
                extra_ca_bundle: Some("PEM".to_string()),
                ..settings()
            };
            let m = job(&s);
            assert!(has_env(&m), "hardened {hardened}");
            assert!(has_mount(&m), "hardened {hardened}");
        }
        let secret = extra_ca_secret_manifest("cloacina-tenant-acme", "PEM");
        assert_eq!(secret["metadata"]["name"], "cloacina-extra-ca-bundle");
        assert_eq!(secret["stringData"]["ca-bundle.pem"], "PEM");
    }

    /// CLOACINA-T-1497: the server has an extra CA file. Then the init
    /// container `fetch` mounts the Secret and gets the variable too. Thus
    /// git, cargo and uv in the fetch trust the extra CAs. This applies to a
    /// package build and a maintenance build. With no file, neither
    /// container has them.
    #[test]
    fn the_fetch_container_mounts_the_extra_ca_bundle_only_when_set() {
        let mount = ("extra-ca".to_string(), "/etc/cloacina/extra-ca".to_string());
        let has_env = |c: &serde_json::Value| {
            c["env"].as_array().is_some_and(|env| {
                env.iter().any(|e| {
                    e["name"] == "CLOACINA_EXTRA_CA_BUNDLE"
                        && e["value"] == "/etc/cloacina/extra-ca/ca-bundle.pem"
                })
            })
        };
        let runs = [
            package(),
            BuildRun::Maintenance {
                limits: vec![BuildLimits::default()],
            },
        ];
        for run in &runs {
            for bundle in [None, Some("PEM".to_string())] {
                let s = CompilerSettings {
                    extra_ca_bundle: bundle.clone(),
                    ..settings()
                };
                let m = build_job_manifest(
                    "cloacina-tenant-acme",
                    "acme",
                    run,
                    &s,
                    &s.default_build_resources(),
                );
                let pod = &m["spec"]["template"]["spec"];
                let fetch = &pod["initContainers"][0];
                assert_eq!(fetch["name"], FETCH_CONTAINER_NAME);
                let set = bundle.is_some();
                for container in [fetch, &pod["containers"][0]] {
                    let name = &container["name"];
                    assert_eq!(has_env(container), set, "{name}: the variable");
                    let mounted = mounts_named(container).contains(&mount);
                    assert_eq!(mounted, set, "{name}: the mount");
                    if set {
                        let m = container["volumeMounts"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|v| v["name"] == "extra-ca")
                            .unwrap();
                        assert_eq!(m["readOnly"], true, "{name}");
                    }
                }
                let volumes = pod["volumes"].as_array().unwrap();
                let ca_volumes = volumes.iter().filter(|v| v["name"] == "extra-ca").count();
                assert_eq!(
                    ca_volumes,
                    usize::from(set),
                    "one volume for both containers"
                );
            }
        }
    }

    #[test]
    fn the_database_url_is_only_in_the_secret() {
        let s = settings();
        let m = job(&s);
        let text = m.to_string();
        assert!(!text.contains("s3cret"), "the URL is in the Job");
        assert!(!text.contains("--database-url"));
        let env = &env_of(&m)[0];
        assert_eq!(env["name"], "DATABASE_URL");
        assert_eq!(
            env["valueFrom"]["secretKeyRef"]["name"],
            COMPILER_SECRET_NAME
        );
        assert_eq!(env["valueFrom"]["secretKeyRef"]["key"], COMPILER_SECRET_KEY);
        let secret = database_secret_manifest("cloacina-tenant-acme", URL);
        assert_eq!(secret["stringData"][COMPILER_SECRET_KEY], URL);
        let policy = compiler_network_policy_manifest("cloacina-tenant-acme", "kube-system", &s);
        assert!(!policy.to_string().contains("s3cret"));
        assert!(!format!("{s:?}").contains("s3cret"));
    }

    // -- the Python settings (CLOACINA-T-1117) -------------------------------

    fn python_settings() -> CompilerSettings {
        let mut s = settings();
        s.python = TenantPythonSettings {
            platforms: vec!["x86_64-linux".to_string()],
            version: Some("3.12".to_string()),
            index_url: Some("https://robin:idx-pw@pypi.example.com/simple".to_string()),
            wheel_dir: Some("/opt/wheels".to_string()),
            offline: false,
            uv_cache_dir: None,
            cache_size: "6Gi".to_string(),
        };
        s.home_size = "5Gi".to_string();
        s.cache.kind = CacheKind::None;
        s
    }

    #[test]
    fn the_build_gets_the_python_settings() {
        let s = python_settings();
        let m = build_job_manifest(
            "cloacina-tenant-public",
            "public",
            &package(),
            &s,
            &s.default_build_resources(),
        );
        assert_eq!(
            env_value(&m, "CLOACINA_COMPILER_PYTHON_PLATFORMS"),
            "x86_64-linux"
        );
        assert_eq!(env_value(&m, "CLOACINA_COMPILER_PYTHON_VERSION"), "3.12");
        assert_eq!(
            env_value(&m, "CLOACINA_COMPILER_PYTHON_WHEEL_DIR"),
            "/opt/wheels"
        );
        let volumes = m["spec"]["template"]["spec"]["volumes"].as_array().unwrap();
        assert_eq!(volumes[0]["emptyDir"]["sizeLimit"], "5Gi");
        assert_eq!(volumes[4]["emptyDir"]["sizeLimit"], "6Gi");
    }

    /// CLOACINA-T-1484: the Python index URL of the server is in no Job and
    /// in no compiler Secret, for `public` too. The fetch container reads it
    /// from the package sources Secret (CLOACINA-T-1483 puts it there for
    /// `public` only). The compiler Secret writes the key empty, which clears
    /// the copy of an older server.
    #[test]
    fn the_server_python_index_is_in_no_job_and_no_compiler_secret() {
        let s = python_settings();
        for tenant in ["public", "acme"] {
            let m = build_job_manifest("ns", tenant, &package(), &s, &s.default_build_resources());
            for container in ["containers", "initContainers"] {
                let env = m["spec"]["template"]["spec"][container][0]["env"]
                    .as_array()
                    .unwrap();
                assert!(
                    !env.iter()
                        .any(|e| e["name"] == "CLOACINA_COMPILER_PYTHON_INDEX_URL"),
                    "{tenant} {container}"
                );
            }
            assert!(!m.to_string().contains("idx-pw"));
        }
        assert!(!format!("{s:?}").contains("idx-pw"));
        let secret = compiler_secret_manifest("cloacina-tenant-public", URL);
        assert_eq!(secret["stringData"][COMPILER_SECRET_INDEX_KEY], "");
        assert!(!secret.to_string().contains("idx-pw"));
    }

    // -- the fetch container (CLOACINA-T-1484) ---------------------------------

    fn mounts_named(container: &serde_json::Value) -> Vec<(String, String)> {
        container["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["name"].as_str().unwrap().to_string(),
                    v["mountPath"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn strings(v: &serde_json::Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_string())
            .collect()
    }

    /// REQ-006: the init container `fetch` mounts the package sources
    /// Secrets (both optional, the operator's first) and a private folder in
    /// memory. The build container runs the code of the package. It mounts
    /// neither and reads no key of them. The credentials are not in its
    /// environment and not on its file system. The two share the home, where
    /// the hand-off is, and the caches. A maintenance build gets the same
    /// two containers (CLOACINA-T-1496).
    #[test]
    // Cognitive complexity 30 (limit 25): CLOACINA-T-1565 splits this function.
    #[allow(clippy::cognitive_complexity)]
    fn the_fetch_container_gets_the_sources_and_the_build_container_none() {
        const SOURCES: [&str; 2] = [
            "cloacina-package-sources-operator",
            "cloacina-package-sources",
        ];
        let cases = [
            settings(),
            CompilerSettings {
                cache: BuildCacheSettings {
                    kind: CacheKind::None,
                    ..BuildCacheSettings::default()
                },
                ..settings()
            },
            sccache_settings_of(SCCACHE_KEYS),
        ]
        .into_iter()
        .flat_map(|s| {
            [
                package(),
                BuildRun::Maintenance {
                    limits: vec![BuildLimits::default()],
                },
            ]
            .map(|run| (s.clone(), run))
        });
        for (s, run) in cases {
            let m = build_job_manifest(
                "cloacina-tenant-acme",
                "acme",
                &run,
                &s,
                &s.default_build_resources(),
            );
            let pod = &m["spec"]["template"]["spec"];
            let fetch = &pod["initContainers"][0];
            let build = &pod["containers"][0];
            assert_eq!(pod["initContainers"].as_array().unwrap().len(), 1);
            assert_eq!(fetch["name"], FETCH_CONTAINER_NAME);
            assert_eq!(fetch["image"], build["image"]);
            assert_eq!(fetch["securityContext"], build["securityContext"]);
            assert_eq!(fetch["resources"], build["resources"]);

            let fetch_args = strings(&fetch["args"]);
            match &run {
                BuildRun::Package { .. } => assert_eq!(pair(&fetch_args, "--build-id"), ID),
                BuildRun::Maintenance { .. } => {
                    assert!(fetch_args.contains(&"--maintenance".to_string()));
                    assert!(args_of(&m).contains(&"--maintenance".to_string()));
                }
            }
            assert!(fetch_args.contains(&"--fetch-only".to_string()));
            assert_eq!(pair(&fetch_args, "--fetch-dir"), "/var/cloacina/home/fetch");
            assert_eq!(
                pair(&fetch_args, "--fetch-private-dir"),
                "/var/cloacina/fetch-private"
            );
            let sources: Vec<&String> = fetch_args
                .iter()
                .enumerate()
                .filter(|(i, _)| *i > 0 && fetch_args[i - 1] == "--package-sources")
                .map(|(_, a)| a)
                .collect();
            assert_eq!(
                sources,
                SOURCES
                    .map(|s| format!("/var/cloacina/package-sources/{s}"))
                    .iter()
                    .collect::<Vec<_>>()
            );

            let fetch_mounts = mounts_named(fetch);
            for name in SOURCES.iter().chain(&["fetch-private"]) {
                assert!(
                    fetch_mounts.iter().any(|(n, _)| n == name),
                    "the fetch container mounts {name}"
                );
            }
            // Both share the home and the caches of the build.
            for mount in mounts_named(build) {
                assert!(fetch_mounts.contains(&mount), "{mount:?}");
            }

            // The build container: no Secret of the sources, no private
            // folder, no key of them, no index URL, no fetch flag.
            let build_mounts = mounts_named(build);
            for name in SOURCES.iter().chain(&["fetch-private"]) {
                assert!(
                    !build_mounts.iter().any(|(n, _)| n == name),
                    "the build container mounts {name}"
                );
            }
            let build_text = build.to_string();
            for word in [
                "cloacina-package-sources",
                "fetch-private",
                "CLOACINA_COMPILER_PYTHON_INDEX_URL",
                "--fetch-only",
                "--package-sources",
            ] {
                assert!(!build_text.contains(word), "the build container has {word}");
            }
            assert_eq!(
                pair(&args_of(&m), "--fetch-dir"),
                "/var/cloacina/home/fetch"
            );

            // The fetch builds nothing: no build cache key.
            let fetch_env = fetch["env"].to_string();
            for name in ["AWS_", "SCCACHE_", "RUSTC_WRAPPER"] {
                assert!(!fetch_env.contains(name), "the fetch container has {name}");
            }

            let volumes = pod["volumes"].as_array().unwrap();
            for secret in SOURCES {
                let v = volumes.iter().find(|v| v["name"] == secret).unwrap();
                assert_eq!(
                    v["secret"],
                    serde_json::json!({ "secretName": secret, "optional": true, "defaultMode": 0o440 })
                );
            }
            let private = volumes
                .iter()
                .find(|v| v["name"] == "fetch-private")
                .unwrap();
            assert_eq!(private["emptyDir"]["medium"], "Memory");
        }
        assert!(FETCH_DIR.starts_with(HOME_DIR));
    }

    /// An unhardened pod (a development image) has no fetch container and no
    /// package sources, for a package build and a maintenance build
    /// (CLOACINA-T-1484, CLOACINA-T-1496).
    #[test]
    fn unhardened_jobs_have_no_fetch_container() {
        let mut s = settings();
        s.hardened = false;
        for run in [package(), BuildRun::Maintenance { limits: vec![] }] {
            let m = build_job_manifest("ns", "acme", &run, &s, &s.default_build_resources());
            assert!(
                m["spec"]["template"]["spec"]
                    .get("initContainers")
                    .is_none()
            );
            assert!(!m.to_string().contains("package-sources"));
            assert!(!m.to_string().contains("--fetch-dir"));
        }
    }

    #[test]
    fn with_no_python_settings_the_build_keeps_its_defaults() {
        let names: Vec<String> = env_of(&job(&settings()))
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_string())
            .collect();
        let python: Vec<&String> = names
            .iter()
            .filter(|n| n.starts_with("CLOACINA_COMPILER_PYTHON_"))
            .collect();
        assert_eq!(python, ["CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR"]);
        let mut s = settings();
        s.hardened = false;
        assert!(
            !s.plain_env(false)
                .iter()
                .any(|(k, _)| k.starts_with("CLOACINA_COMPILER_PYTHON_"))
        );
        let mut s = python_settings();
        s.python.offline = true;
        s.python.uv_cache_dir = Some("/var/cloacina/home/uv".to_string());
        let env = s.plain_env(true);
        assert!(env.contains(&(
            "CLOACINA_COMPILER_PYTHON_OFFLINE".to_string(),
            "true".to_string()
        )));
        assert!(env.contains(&(
            "CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR".to_string(),
            "/var/cloacina/home/uv".to_string()
        )));
    }

    /// CLOACINA-T-1117, CLOACINA-T-1188: the compiler images hold `uv` and a
    /// Python interpreter, with one uv version.
    #[test]
    fn the_compiler_image_holds_uv_and_python() {
        let images = [
            (
                "deploy/docker/compiler.Dockerfile",
                include_str!("../../../../deploy/docker/compiler.Dockerfile"),
            ),
            (
                "docker/Dockerfile.compiler",
                include_str!("../../../../docker/Dockerfile.compiler"),
            ),
        ];
        let mut uv_versions = Vec::new();
        for (path, dockerfile) in images {
            let lines: Vec<&str> = dockerfile.lines().map(str::trim).collect();
            assert!(
                lines
                    .iter()
                    .any(|l| l.starts_with("COPY --from=uv /uv /usr/local/bin/uv")),
                "{path} does not copy uv"
            );
            assert!(
                lines.contains(&"python3 \\"),
                "{path} does not install python3"
            );
            // CLOACINA-T-1484: cargo fetches git dependencies with the git
            // program (`git-fetch-with-cli`), and git over SSH needs ssh.
            for package in ["git \\", "openssh-client \\"] {
                assert!(
                    lines.contains(&package),
                    "{path} does not install {package}"
                );
            }
            uv_versions.push(
                lines
                    .iter()
                    .find_map(|l| l.strip_prefix("ARG UV_VERSION="))
                    .unwrap_or_else(|| panic!("{path} has no ARG UV_VERSION"))
                    .to_string(),
            );
        }
        assert_eq!(uv_versions[0], uv_versions[1]);
    }

    /// CLOACINA-T-1411: both compiler images install one pinned sccache release,
    /// check it by its SHA-256, and run it.
    #[test]
    fn the_compiler_images_hold_one_pinned_sccache() {
        let images = [
            include_str!("../../../../deploy/docker/compiler.Dockerfile"),
            include_str!("../../../../docker/Dockerfile.compiler"),
        ];
        let arg = |dockerfile: &str, name: &str| -> String {
            dockerfile
                .lines()
                .map(str::trim)
                .find_map(|l| l.strip_prefix(&format!("ARG {name}=")))
                .unwrap_or_else(|| panic!("no ARG {name}"))
                .to_string()
        };
        for name in [
            "SCCACHE_VERSION",
            "SCCACHE_SHA256_AMD64",
            "SCCACHE_SHA256_ARM64",
        ] {
            let values: Vec<String> = images.iter().map(|d| arg(d, name)).collect();
            assert!(!values[0].is_empty(), "{name}");
            assert_eq!(values[0], values[1], "{name}");
        }
        for dockerfile in images {
            assert!(dockerfile.contains("sha256sum -c"));
            assert!(
                dockerfile
                    .contains("COPY --from=sccache /usr/local/bin/sccache /usr/local/bin/sccache")
            );
            assert!(dockerfile.contains("sccache --version"));
        }
    }

    // -- the NetworkPolicy ----------------------------------------------------

    /// The policy selects the build pods by the label of the pods of the Job.
    #[test]
    fn the_default_policy_selects_the_build_pods_and_allows_dns_the_database_and_443() {
        let m =
            compiler_network_policy_manifest("cloacina-tenant-acme", "kube-system", &settings());
        let spec = &m["spec"];
        let selector = &spec["podSelector"]["matchLabels"];
        let pod_labels = &job(&settings())["spec"]["template"]["metadata"]["labels"];
        for (k, v) in selector.as_object().unwrap() {
            assert_eq!(&pod_labels[k], v, "the build pod has {k}={v}");
        }
        assert_eq!(spec["ingress"], serde_json::json!([]));
        let egress = spec["egress"].as_array().unwrap();
        assert_eq!(egress.len(), 3);
        assert_eq!(egress[0]["ports"][0]["port"], 53);
        assert_eq!(
            egress[1]["ports"],
            serde_json::json!([{ "protocol": "TCP", "port": 6432 }])
        );
        let block = &egress[2]["to"][0]["ipBlock"];
        assert_eq!(block["cidr"], "0.0.0.0/0");
        assert!(
            block["except"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e == "10.0.0.0/8")
        );
    }

    #[test]
    fn the_policy_follows_the_egress_settings() {
        let mut s = settings();
        s.crate_egress = CrateEgress::None;
        s.database_cidrs = vec!["10.1.2.3/32".to_string()];
        s.egress_cidrs = vec!["10.9.0.0/24".to_string(), "203.0.113.7/32".to_string()];
        let m = compiler_network_policy_manifest("ns", "kube-system", &s);
        let egress = m["spec"]["egress"].as_array().unwrap();
        assert_eq!(egress.len(), 3);
        assert_eq!(egress[1]["to"][0]["ipBlock"]["cidr"], "10.1.2.3/32");
        assert_eq!(egress[2]["to"][1]["ipBlock"]["cidr"], "203.0.113.7/32");
        assert!(!m.to_string().contains("0.0.0.0/0"));
        s.crate_egress = CrateEgress::All;
        s.egress_cidrs.clear();
        let m = compiler_network_policy_manifest("ns", "kube-system", &s);
        assert_eq!(m["spec"]["egress"][2], serde_json::json!({}));
    }

    // -- KubeBuilds -----------------------------------------------------------

    /// A start makes the namespace, the Secret with a new password, the policy
    /// and the claim, then the Job. A start while a build of the tenant runs
    /// keeps the password.
    #[tokio::test]
    async fn a_start_writes_the_secret_only_when_the_tenant_has_no_live_build() {
        let ops = Arc::new(FakeKube::default());
        let credentials = Arc::new(FakeCredentials::default());
        let b = builds_with(ops.clone(), settings(), credentials.clone());

        b.start(&start("acme", package(), true)).await.unwrap();
        assert_eq!(
            ops.applied_kinds(),
            vec![
                KubeKind::Namespace,
                // CLOACINA-T-1483: the package sources, then the database URL.
                KubeKind::Secret,
                KubeKind::Secret,
                KubeKind::NetworkPolicy
            ]
        );
        assert_eq!(*ops.claims_made.lock().unwrap(), 1);
        assert_eq!(ops.created.lock().unwrap().len(), 1);
        let url = ops.secret.lock().unwrap().clone().unwrap();
        assert!(url.contains("buildpw1"), "{url}");
        assert!(!url.contains("s3cret"));

        b.start(&start(
            "acme",
            BuildRun::Maintenance { limits: vec![] },
            false,
        ))
        .await
        .unwrap();
        assert_eq!(credentials.issued.lock().unwrap().len(), 1);
        let secrets_named = |name: &str| {
            ops.applied
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.0 == KubeKind::Secret && a.2 == name)
                .count()
        };
        assert_eq!(secrets_named(COMPILER_SECRET_NAME), 1);
        // The package sources are written before each build.
        assert_eq!(
            secrets_named(crate::package_sources::PACKAGE_SOURCES_SECRET_NAME),
            2
        );
        assert_eq!(
            *ops.claims_made.lock().unwrap(),
            1,
            "the claim is made once"
        );
        assert_eq!(ops.created.lock().unwrap().len(), 2);

        // With cache `none`, no claim.
        let ops = Arc::new(FakeKube::default());
        let mut s = settings();
        s.cache.kind = CacheKind::None;
        builds(ops.clone(), s)
            .start(&start("acme", package(), true))
            .await
            .unwrap();
        assert!(ops.claims.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_policy_is_not_written_when_fleet_policies_are_off() {
        let ops = Arc::new(FakeKube::default());
        KubeBuilds::new(
            ops.clone(),
            settings(),
            false,
            "kube-system".to_string(),
            Arc::new(FakeCredentials::default()),
            Arc::new(FakeSources::default()),
        )
        .start(&start("acme", package(), true))
        .await
        .unwrap();
        assert!(!ops.applied_kinds().contains(&KubeKind::NetworkPolicy));
    }

    #[tokio::test]
    async fn a_failed_password_issue_starts_nothing() {
        struct Refusing;
        #[async_trait]
        impl BuildCredentials for Refusing {
            async fn issue(
                &self,
                _tenant_id: &str,
            ) -> Result<cloacina::database::BuildCredential, ActuatorError> {
                Err(ActuatorError::Substrate("no admin".to_string()))
            }
        }
        let ops = Arc::new(FakeKube::default());
        let b = KubeBuilds::new(
            ops.clone(),
            settings(),
            true,
            "kube-system".to_string(),
            Arc::new(Refusing),
            Arc::new(FakeSources::default()),
        );
        assert!(b.start(&start("acme", package(), true)).await.is_err());
        assert!(ops.created.lock().unwrap().is_empty());
        assert!(ops.secret.lock().unwrap().is_none());
    }

    /// CLOACINA-T-1483: the Secret of the package sources holds the tenant's
    /// own sources, in the tenant's namespace. Another tenant gets its own
    /// Secret, without them.
    #[tokio::test]
    async fn a_start_writes_the_tenants_own_package_sources() {
        use crate::package_sources::{
            KEY_CARGO_CREDENTIALS, KEY_GIT_CREDENTIALS, PACKAGE_SOURCES_SECRET_NAME, PackageSource,
            SourceCredential, SourceSettings,
        };
        use base64::Engine as _;
        let token = "acme-registry-token";
        let mut sources = FakeSources::default();
        sources.by_tenant.insert(
            "acme".to_string(),
            vec![PackageSource {
                name: "corp-reg".to_string(),
                kind: cloacina_api_types::PackageSourceKind::CargoRegistry,
                settings: SourceSettings {
                    url: Some("sparse+https://cargo.example.com/index/".to_string()),
                    ..Default::default()
                },
                credential: SourceCredential {
                    token: Some(token.to_string()),
                    ..Default::default()
                },
            }],
        );
        let ops = Arc::new(FakeKube::default());
        let b = KubeBuilds::new(
            ops.clone(),
            settings(),
            true,
            "kube-system".to_string(),
            Arc::new(FakeCredentials::default()),
            Arc::new(sources),
        );
        b.start(&start("acme", package(), true)).await.unwrap();
        b.start(&start("beta", package(), true)).await.unwrap();

        let applied = ops.applied.lock().unwrap().clone();
        let secret_of = |namespace: &str| {
            applied
                .iter()
                .find(|a| a.2 == PACKAGE_SOURCES_SECRET_NAME && a.1 == namespace)
                .map(|a| a.3.clone())
                .expect(namespace)
        };
        let decode = |m: &serde_json::Value, key: &str| {
            let raw = m["data"][key].as_str().unwrap();
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .unwrap(),
            )
            .unwrap()
        };
        let acme = secret_of("cloacina-tenant-acme");
        assert!(decode(&acme, KEY_CARGO_CREDENTIALS).contains(token));
        assert_eq!(decode(&acme, KEY_GIT_CREDENTIALS), "");
        let beta = secret_of("cloacina-tenant-beta");
        assert_eq!(decode(&beta, KEY_CARGO_CREDENTIALS), "");
        // The Job's spec holds no credential.
        for job in ops.created.lock().unwrap().iter() {
            assert!(!job.to_string().contains(token));
        }
    }

    /// CLOACINA-T-1483: sources that do not read start no build, and the
    /// error names no credential.
    #[tokio::test]
    async fn package_sources_that_do_not_read_start_nothing() {
        let ops = Arc::new(FakeKube::default());
        let b = KubeBuilds::new(
            ops.clone(),
            settings(),
            true,
            "kube-system".to_string(),
            Arc::new(FakeCredentials::default()),
            Arc::new(FakeSources {
                fail: true,
                ..Default::default()
            }),
        );
        let err = b.start(&start("acme", package(), true)).await.unwrap_err();
        assert!(err.to_string().contains("corp-git"), "{err}");
        assert!(ops.created.lock().unwrap().is_empty());
        assert!(ops.secret.lock().unwrap().is_none());
    }

    /// The ends of the Jobs: running, succeeded, OOMKilled, past the deadline, a
    /// failure with no pod, and a maintenance Job.
    #[tokio::test]
    async fn the_list_reads_the_end_of_each_job() {
        let ops = Arc::new(FakeKube::default());
        let ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
        ops.job("acme", &ids[0].to_string(), JobStatus::Active);
        ops.job("acme", &ids[1].to_string(), JobStatus::Complete);
        let oom = ids[2].to_string();
        ops.job(
            "acme",
            &oom,
            JobStatus::Failed {
                reason: Some("PodFailurePolicy".to_string()),
            },
        );
        ops.pod_ends.lock().unwrap().insert(
            format!("{BUILD_JOB_PREFIX}{oom}"),
            PodEnd {
                reason: Some("OOMKilled".to_string()),
                exit_code: Some(137),
            },
        );
        ops.job(
            "beta",
            &ids[3].to_string(),
            JobStatus::Failed {
                reason: Some("DeadlineExceeded".to_string()),
            },
        );
        ops.job(
            "beta",
            &ids[4].to_string(),
            JobStatus::Failed {
                reason: Some("BackoffLimitExceeded".to_string()),
            },
        );
        ops.job("beta", MAINTENANCE, JobStatus::Active);
        ops.job("beta", "not-a-uuid", JobStatus::Active);

        let list = builds(ops, settings()).list().await.unwrap();
        assert_eq!(list.len(), 6, "the Job with a bad label is left out");
        let state = |i: usize| list[i].state.clone();
        assert_eq!(state(0), BuildState::Running);
        assert_eq!(list[0].package_id, Some(ids[0]));
        assert_eq!(list[0].tenant_id, "acme");
        assert_eq!(state(1), BuildState::Succeeded);
        assert_eq!(
            state(2),
            BuildState::Failed {
                kind: FailureKind::Oom,
                detail: "OOMKilled (exit 137), memory limit 6Gi".to_string()
            }
        );
        assert_eq!(
            state(3),
            BuildState::Failed {
                kind: FailureKind::Deadline,
                detail: "DeadlineExceeded: the Job ran longer than 1020 s".to_string()
            }
        );
        assert_eq!(
            state(4),
            BuildState::Failed {
                kind: FailureKind::Exit,
                detail: "BackoffLimitExceeded".to_string()
            }
        );
        assert_eq!(list[5].package_id, None);
        assert!(list[5].is_running());
    }

    // -- build limits per package (CLOACINA-T-1485) ---------------------------

    fn declared(cpu: &str, memory: &str, timeout_s: u64) -> BuildLimits {
        BuildLimits {
            cpu_request: Some(cpu.to_string()),
            cpu_limit: Some(cpu.to_string()),
            memory_limit: Some(memory.to_string()),
            timeout_s: Some(timeout_s),
            ..BuildLimits::default()
        }
    }

    fn package_with(limits: BuildLimits) -> BuildRun {
        BuildRun::Package {
            id: ID.parse().unwrap(),
            name: "acme_etl".to_string(),
            limits,
        }
    }

    fn capped() -> CompilerSettings {
        let mut s = settings();
        s.build_caps = BuildLimits {
            cpu_request: Some("8".to_string()),
            cpu_limit: Some("8".to_string()),
            memory_request: Some("16Gi".to_string()),
            memory_limit: Some("16Gi".to_string()),
            timeout_s: Some(3600),
        };
        s
    }

    /// A package with no build section gets the defaults as they are: the
    /// same resources, no `--build-timeout-s`, the same address space limit.
    #[test]
    fn a_package_with_no_build_section_builds_as_before() {
        let s = capped();
        let build = s.build_resources(&BuildLimits::default()).unwrap();
        assert_eq!(build, s.default_build_resources());
        assert_eq!(build.timeout_s, None);
        assert_eq!(build.rlimit_mem, "8G");
        // So with a cap below a default: a package that declares nothing
        // never meets the cap.
        let mut low = settings();
        low.build_caps.cpu_limit = Some("1".to_string());
        assert_eq!(
            low.build_resources(&BuildLimits::default()).unwrap(),
            low.default_build_resources()
        );
    }

    /// A maintenance build gets the largest value of the defaults and of each
    /// package it may rebuild. A package over a cap adds nothing.
    #[test]
    fn a_maintenance_build_gets_the_largest_values_of_its_packages() {
        let s = capped();
        assert_eq!(
            s.maintenance_build_resources(&[]),
            s.default_build_resources()
        );
        let over_cap = declared("16", "64Gi", 7200);
        let build = s.maintenance_build_resources(&[
            declared("4", "4Gi", 900),
            declared("1", "12Gi", 1800),
            over_cap,
        ]);
        assert_eq!(build.resources.cpu_request, "4");
        assert_eq!(build.resources.cpu_limit, "4");
        assert_eq!(build.resources.memory_request, "4Gi");
        assert_eq!(build.resources.memory_limit, "12Gi");
        assert_eq!(build.rlimit_mem, "16384M");
        assert_eq!(build.timeout_s, Some(1800));
    }

    /// The Job of a package that declares its limits: its resources, its
    /// `CARGO_BUILD_JOBS`, its address space limit and its deadline.
    #[test]
    fn the_job_uses_the_values_the_package_declares() {
        let s = capped();
        let build = s.build_resources(&declared("4", "12Gi", 1800)).unwrap();
        let m = build_job_manifest("ns", "acme", &package(), &s, &build);
        let container = &m["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(
            container["resources"],
            serde_json::json!({
                "requests": { "cpu": "4", "memory": "4Gi" },
                "limits": { "cpu": "4", "memory": "12Gi" },
            })
        );
        assert_eq!(env_value(&m, "CARGO_BUILD_JOBS"), "4");
        let args = args_of(&m);
        // 12Gi at the default ratio of 8G to 6Gi.
        assert_eq!(pair(&args, "--build-rlimit-mem"), "16384M");
        assert_eq!(pair(&args, "--build-timeout-s"), "1800");
        assert_eq!(m["spec"]["activeDeadlineSeconds"], 1800 + 420);

        // A CPU limit of 2.5 gives 3 jobs; a package that declares only its
        // CPU keeps the default address space limit and timeout.
        let only_cpu = BuildLimits {
            cpu_limit: Some("2500m".to_string()),
            ..BuildLimits::default()
        };
        let build = s.build_resources(&only_cpu).unwrap();
        let m = build_job_manifest("ns", "acme", &package(), &s, &build);
        assert_eq!(env_value(&m, "CARGO_BUILD_JOBS"), "3");
        assert_eq!(pair(&args_of(&m), "--build-rlimit-mem"), "8G");
        assert!(!args_of(&m).iter().any(|a| a == "--build-timeout-s"));
    }

    #[test]
    fn the_address_space_limit_follows_the_memory_limit_at_the_operator_ratio() {
        assert_eq!(scaled_rlimit_mem("8G", "6Gi", "6Gi").unwrap(), "8192M");
        assert_eq!(scaled_rlimit_mem("8G", "6Gi", "3Gi").unwrap(), "4096M");
        assert_eq!(scaled_rlimit_mem("12G", "12Gi", "1000M").unwrap(), "954M");
        // Past what `--build-rlimit-mem` can hold.
        assert!(scaled_rlimit_mem("16G", "1Mi", "7Ei").is_err());
    }

    /// The cap went down after the upload: the start refuses the build with
    /// the cap, and makes nothing in the cluster.
    #[tokio::test]
    async fn a_build_over_the_cap_now_is_refused_before_anything_is_made() {
        let ops = Arc::new(FakeKube::default());
        let b = builds(ops.clone(), capped());
        b.start(&start(
            "acme",
            package_with(declared("4", "12Gi", 1800)),
            true,
        ))
        .await
        .unwrap();
        let created = ops.created.lock().unwrap().clone();
        assert_eq!(
            created[0]["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"],
            "12Gi"
        );

        let mut lower = capped();
        lower.build_caps.memory_limit = Some("8Gi".to_string());
        let ops = Arc::new(FakeKube::default());
        let b = builds(ops.clone(), lower);
        let err = b
            .start(&start(
                "acme",
                package_with(declared("4", "12Gi", 1800)),
                true,
            ))
            .await
            .unwrap_err();
        match err {
            ActuatorError::BuildRefused(reason) => {
                assert!(reason.contains("memory_limit = '12Gi'"), "{reason}");
                assert!(reason.contains("cap of '8Gi'"), "{reason}");
            }
            other => panic!("not refused: {other}"),
        }
        assert!(ops.created.lock().unwrap().is_empty());
        assert!(ops.applied.lock().unwrap().is_empty());
        assert!(ops.secret.lock().unwrap().is_none());
    }

    /// The end of a Job names its own memory limit and deadline.
    #[tokio::test]
    async fn a_failed_job_names_its_own_memory_limit_and_deadline() {
        let ops = Arc::new(FakeKube::default());
        let b = builds(ops.clone(), capped());
        b.start(&start(
            "acme",
            package_with(declared("4", "12Gi", 1800)),
            true,
        ))
        .await
        .unwrap();
        ops.jobs.lock().unwrap()[0].status = JobStatus::Failed {
            reason: Some("PodFailurePolicy".to_string()),
        };
        ops.pod_ends.lock().unwrap().insert(
            format!("{BUILD_JOB_PREFIX}{ID}"),
            PodEnd {
                reason: Some("OOMKilled".to_string()),
                exit_code: Some(137),
            },
        );
        assert_eq!(
            b.list().await.unwrap()[0].state,
            BuildState::Failed {
                kind: FailureKind::Oom,
                detail: "OOMKilled (exit 137), memory limit 12Gi".to_string()
            }
        );
        ops.jobs.lock().unwrap()[0].status = JobStatus::Failed {
            reason: Some("DeadlineExceeded".to_string()),
        };
        assert_eq!(
            b.list().await.unwrap()[0].state,
            BuildState::Failed {
                kind: FailureKind::Deadline,
                detail: "DeadlineExceeded: the Job ran longer than 2220 s".to_string()
            }
        );
    }

    #[test]
    fn the_caps_are_read_and_a_default_above_its_cap_stops_the_start() {
        let s = CompilerSettings::from_lookup(
            URL,
            lookup(&[
                ("CLOACINA_TENANT_COMPILERS", "true"),
                ("CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST", "4"),
                ("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", "8"),
                ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST", "12Gi"),
                ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "16Gi"),
                ("CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S", "3600"),
            ]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            s.build_caps,
            BuildLimits {
                cpu_request: Some("4".to_string()),
                cpu_limit: Some("8".to_string()),
                memory_request: Some("12Gi".to_string()),
                memory_limit: Some("16Gi".to_string()),
                timeout_s: Some(3600),
            }
        );
        let policy = s.build_policy().unwrap();
        assert_eq!(policy.cap().cpu_limit, "8");
        assert_eq!(policy.default_values().cpu_limit, "2");

        // No cap set: each cap is the default.
        let s = with("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "3")
            .unwrap()
            .unwrap();
        let policy = s.build_policy().unwrap();
        assert_eq!(policy.cap().cpu_limit, "3");
        assert_eq!(policy.cap().timeout_s, 600);

        for (key, value) in [
            ("CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT", "lots"),
            ("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "16GB"),
            ("CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S", "0"),
            ("CLOACINA_TENANT_COMPILER_MEMORY_LIMIT", "6GB"),
            ("CLOACINA_TENANT_COMPILER_CPU_REQUEST", "one"),
        ] {
            let err = with(key, value).unwrap_err();
            assert!(err.starts_with(key), "{key}={value}: {err}");
        }
        // A cap below its default stops the start and names both.
        let err = with("CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT", "4Gi").unwrap_err();
        assert!(
            err.contains("memory_limit '6Gi' is above its cap '4Gi'"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_delete_removes_the_job_and_the_upgrade_deletes_the_old_deployment() {
        let ops = Arc::new(FakeKube::default());
        ops.job("acme", ID, JobStatus::Complete);
        let b = builds(ops.clone(), settings());
        let listed = b.list().await.unwrap();
        b.delete(&listed[0]).await.unwrap();
        assert!(ops.jobs.lock().unwrap().is_empty());
        assert_eq!(
            ops.deleted_jobs.lock().unwrap()[0],
            (
                "cloacina-tenant-acme".to_string(),
                format!("cloacina-build-{ID}")
            )
        );

        b.remove_old("acme").await.unwrap();
        assert_eq!(
            ops.deleted.lock().unwrap()[0],
            (
                KubeKind::Deployment,
                "cloacina-tenant-acme".to_string(),
                "cloacina-compiler".to_string()
            )
        );
    }

    /// A tenant removal deletes its Jobs, its policy and its claim, and writes
    /// empty values in its Secret. Another tenant keeps its Jobs. A second
    /// removal succeeds.
    #[tokio::test]
    async fn a_removed_tenant_loses_its_jobs_policy_claim_and_database_url() {
        let ops = Arc::new(FakeKube::default());
        let b = builds(ops.clone(), python_settings_on_volume());
        b.start(&start("acme", package(), true)).await.unwrap();
        ops.job("beta", ID, JobStatus::Active);

        b.remove("acme").await.unwrap();
        let jobs = ops.jobs.lock().unwrap().clone();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].tenant_id, "beta");
        assert!(ops.deleted.lock().unwrap().contains(&(
            KubeKind::NetworkPolicy,
            "cloacina-tenant-acme".to_string(),
            COMPILER_NAME.to_string()
        )));
        assert!(ops.claims.lock().unwrap().is_empty());
        // CLOACINA-T-1483: the package sources go too.
        assert!(
            ops.patches
                .lock()
                .unwrap()
                .contains(&crate::package_sources::empty_secret_patch())
        );
        let patch = ops.patches.lock().unwrap().last().cloned().unwrap();
        assert_eq!(patch["stringData"][COMPILER_SECRET_KEY], "");
        assert_eq!(patch["stringData"][COMPILER_SECRET_INDEX_KEY], "");
        assert!(!patch.to_string().contains("idx-pw"));
        assert_eq!(ops.secret.lock().unwrap().as_deref(), Some(""));

        b.remove("acme").await.unwrap();
        assert_eq!(*ops.claim_deletes.lock().unwrap(), 2);

        // A tenant that never had a build gets no Secret.
        let ops = Arc::new(FakeKube::default());
        builds(ops.clone(), settings())
            .remove("gamma")
            .await
            .unwrap();
        assert!(ops.secret.lock().unwrap().is_none());
        assert!(ops.applied.lock().unwrap().is_empty());
    }

    fn python_settings_on_volume() -> CompilerSettings {
        let mut s = python_settings();
        s.cache.kind = CacheKind::Volume;
        s
    }

    // -- the settings -------------------------------------------------------

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    fn with(key: &'static str, value: &'static str) -> Result<Option<CompilerSettings>, String> {
        CompilerSettings::from_lookup(URL, move |k| {
            if k == "CLOACINA_TENANT_COMPILERS" {
                Some("true".to_string())
            } else if k == key {
                Some(value.to_string())
            } else {
                None
            }
        })
    }

    #[test]
    fn builds_are_off_unless_switched_on() {
        assert!(
            CompilerSettings::from_lookup(URL, lookup(&[]))
                .unwrap()
                .is_none()
        );
        assert!(
            CompilerSettings::from_lookup(URL, lookup(&[("CLOACINA_TENANT_COMPILERS", "false")]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn the_defaults_are_sixteen_builds_the_volume_cache_and_the_job_resources() {
        let s =
            CompilerSettings::from_lookup(URL, lookup(&[("CLOACINA_TENANT_COMPILERS", "true")]))
                .unwrap()
                .unwrap();
        assert_eq!(s.database_url, URL);
        assert_eq!(s.max_builds, 16);
        assert_eq!(s.cache, BuildCacheSettings::default());
        assert_eq!(s.cache.kind, CacheKind::Volume);
        assert_eq!(s.cache.access_mode, CacheAccessMode::ReadWriteOnce);
        assert_eq!(s.build_rlimit_mem, "8G");
        assert_eq!(s.resources.cpu_request, "1");
        assert_eq!(s.resources.memory_request, "4Gi");
        assert_eq!(s.resources.cpu_limit, "2");
        assert_eq!(s.resources.memory_limit, "6Gi");
        assert_eq!(s.crate_egress, CrateEgress::Internet);
        assert!(s.hardened);
        assert_eq!(s.home_size, "4Gi");
        assert_eq!(
            s.python,
            TenantPythonSettings {
                cache_size: "4Gi".to_string(),
                ..TenantPythonSettings::default()
            }
        );
        assert!(
            !s.build_args("acme", &package(), true, &s.default_build_resources())
                .iter()
                .any(|a| a.starts_with("--cargo-flags"))
        );
    }

    #[test]
    fn the_settings_are_read_from_the_environment() {
        let s = CompilerSettings::from_lookup(
            URL,
            lookup(&[
                ("CLOACINA_TENANT_COMPILERS", "true"),
                ("CLOACINA_TENANT_COMPILER_IMAGE", "registry.example/c:1"),
                (
                    "CLOACINA_TENANT_COMPILER_DATABASE_URL",
                    "postgres://builder@db/c",
                ),
                ("CLOACINA_TENANT_COMPILER_CARGO_FLAGS", "build  --lib"),
                ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "40"),
                ("CLOACINA_TENANT_COMPILER_CACHE", "none"),
                (
                    "CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE",
                    "ReadWriteMany",
                ),
                ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "1.5Ti"),
                (
                    "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
                    "fast-ssd",
                ),
                ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "12G"),
                ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "3500m"),
                ("CLOACINA_TENANT_COMPILER_EGRESS", "none"),
                (
                    "CLOACINA_TENANT_COMPILER_EGRESS_CIDRS",
                    "10.9.0.0/24, 203.0.113.7/32",
                ),
                ("CLOACINA_TENANT_COMPILER_HARDENED", "false"),
                ("CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S", "1200"),
                ("CLOACINA_TENANT_COMPILER_DEV_WORKSPACE", "/workspace"),
                (
                    "CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS",
                    "aarch64-linux, x86_64-linux,aarch64-linux",
                ),
                ("CLOACINA_TENANT_COMPILER_PYTHON_VERSION", "3.12"),
                ("CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE", "true"),
                ("CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR", "/cache/uv"),
            ]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(s.image, "registry.example/c:1");
        assert_eq!(s.database_url, "postgres://builder@db/c");
        assert_eq!(s.cargo_flags, vec!["build", "--lib"]);
        assert_eq!(s.max_builds, 40);
        assert_eq!(
            s.cache,
            BuildCacheSettings {
                kind: CacheKind::None,
                size: "1.5Ti".to_string(),
                storage_class: Some("fast-ssd".to_string()),
                access_mode: CacheAccessMode::ReadWriteMany,
                sccache: None,
            }
        );
        assert_eq!(s.build_rlimit_mem, "12G");
        assert_eq!(s.resources.cpu_limit, "3500m");
        assert_eq!(s.crate_egress, CrateEgress::None);
        assert_eq!(s.egress_cidrs, vec!["10.9.0.0/24", "203.0.113.7/32"]);
        assert!(!s.hardened);
        assert_eq!(s.build_timeout_s, Some(1200));
        assert_eq!(s.python.platforms, vec!["aarch64-linux", "x86_64-linux"]);
        assert!(s.python.offline);
        assert_eq!(
            s.plain_env(false)[0],
            (
                "CLOACINA_COMPILER_DEV_WORKSPACE".to_string(),
                "/workspace".to_string()
            )
        );
    }

    #[test]
    fn a_value_that_cannot_be_used_is_an_error_that_names_the_setting() {
        for (key, value) in [
            ("CLOACINA_TENANT_COMPILER_EGRESS", "open"),
            ("CLOACINA_TENANT_COMPILER_EGRESS_CIDRS", "10.0.0.0"),
            ("CLOACINA_TENANT_COMPILER_DATABASE_CIDRS", "10.0.0.0/40"),
            ("CLOACINA_TENANT_COMPILER_HARDENED", "maybe"),
            ("CLOACINA_TENANT_COMPILER_TARGET_DIR", "target"),
            ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "0"),
            ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "many"),
            ("CLOACINA_TENANT_COMPILER_MAX_BUILDS", "99999999999"),
            ("CLOACINA_TENANT_COMPILER_CACHE", "on"),
            ("CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE", "ReadOnlyMany"),
            ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "lots"),
            ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "0Gi"),
            ("CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE", "20GB"),
            (
                "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
                "Fast_SSD",
            ),
            ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "two"),
            ("CLOACINA_TENANT_COMPILER_CPU_LIMIT", "0"),
            ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "8Gi"),
            ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "0G"),
            ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "1.5G"),
            ("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "17179869184G"),
            ("CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS", "riscv64-linux"),
            ("CLOACINA_TENANT_COMPILER_PYTHON_VERSION", "3.x"),
            ("CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR", "wheels"),
            ("CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR", "cache"),
            // Hardened and offline with no wheel folder.
            ("CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE", "true"),
        ] {
            let err = with(key, value).unwrap_err();
            assert!(err.starts_with(key), "{key}={value}: {err}");
        }
        for ok in ["8G", "6144M", "8589934592", "1k"] {
            assert!(build_size_bytes(ok).is_some(), "{ok}");
        }
        for ok in ["20Gi", "500M", "1", "0.5Ti", "100k"] {
            assert!(valid_storage_quantity(ok), "{ok}");
        }
        assert_eq!(cpus_rounded_up("2"), Some(2));
        assert_eq!(cpus_rounded_up("250m"), Some(1));
        assert_eq!(cpus_rounded_up("2.5"), Some(3));
        assert_eq!(cpus_rounded_up("0m"), None);
    }

    // -- one pin for each setting (CLOACINA-T-1445) ---------------------------

    /// One setting of [`CompilerSettings::from_lookup`]. It gives the field
    /// that the setting sets, as debug text, with no value and with a valid
    /// value. It also gives the full error of an invalid value.
    struct Pin {
        key: &'static str,
        field: fn(&CompilerSettings) -> String,
        default: &'static str,
        valid: &'static str,
        /// More settings that the valid value needs.
        context: &'static [(&'static str, &'static str)],
        read: &'static str,
        /// The invalid value and its full error. `None`: each value is valid.
        invalid: Option<(&'static str, &'static str)>,
    }

    /// The settings in the order the function reads them. Two rows read the
    /// same key when a value can fail in two ways.
    fn pins() -> Vec<Pin> {
        fn p(
            key: &'static str,
            field: fn(&CompilerSettings) -> String,
            default: &'static str,
            valid: &'static str,
            read: &'static str,
            invalid: Option<(&'static str, &'static str)>,
        ) -> Pin {
            Pin {
                key,
                field,
                default,
                valid,
                context: &[],
                read,
                invalid,
            }
        }
        vec![
            p(
                "CLOACINA_TENANT_COMPILER_DATABASE_URL",
                |s| s.database_url.clone(),
                URL,
                "postgres://builder@db/c",
                "postgres://builder@db/c",
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_IMAGE",
                |s| s.image.clone(),
                "cloacina-compiler:latest",
                "registry.example/c:1",
                "registry.example/c:1",
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CARGO_FLAGS",
                |s| format!("{:?}", s.cargo_flags),
                "[]",
                " build  --lib ",
                r#"["build", "--lib"]"#,
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_DEV_WORKSPACE",
                |s| format!("{:?}", s.dev_workspace),
                "None",
                "/workspace",
                r#"Some("/workspace")"#,
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_VENDOR_DIR",
                |s| format!("{:?}", s.vendor_dir),
                "None",
                "/vendor",
                r#"Some("/vendor")"#,
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_TARGET_DIR",
                |s| s.target_dir.clone(),
                "/workspace/target",
                "/t",
                "/t",
                Some((
                    "target",
                    "CLOACINA_TENANT_COMPILER_TARGET_DIR: 'target' is not an absolute path",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S",
                |s| format!("{:?}", s.build_timeout_s),
                "None",
                " 1200 ",
                "Some(1200)",
                Some((
                    "soon",
                    "CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S: 'soon' is not a whole number",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM",
                |s| s.build_rlimit_mem.clone(),
                "8G",
                "12G",
                "12G",
                Some((
                    "8Gi",
                    "CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM: '8Gi' is not a size above zero: a whole number of bytes, or one with the suffix K, M or G",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_BUILDS",
                |s| s.max_builds.to_string(),
                "16",
                "40",
                "40",
                Some((
                    "many",
                    "CLOACINA_TENANT_COMPILER_MAX_BUILDS: 'many' is not a whole number",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_BUILDS",
                |s| s.max_builds.to_string(),
                "16",
                "4294967295",
                "4294967295",
                Some((
                    "0",
                    "CLOACINA_TENANT_COMPILER_MAX_BUILDS: '0' is not from 1 to 4294967295",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CPU_REQUEST",
                |s| s.resources.cpu_request.clone(),
                "1",
                "500m",
                "500m",
                Some((
                    "one",
                    "CLOACINA_TENANT_COMPILER_CPU_REQUEST: 'one' is not a valid quantity: it has no digits; a CPU quantity, for example 2 or 1500m",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MEMORY_REQUEST",
                |s| s.resources.memory_request.clone(),
                "4Gi",
                "2Gi",
                "2Gi",
                Some((
                    "2GB",
                    "CLOACINA_TENANT_COMPILER_MEMORY_REQUEST: '2GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CPU_LIMIT",
                |s| s.resources.cpu_limit.clone(),
                "2",
                "3500m",
                "3500m",
                Some((
                    "two",
                    "CLOACINA_TENANT_COMPILER_CPU_LIMIT: 'two' is not a valid quantity: it has no digits; a CPU quantity, for example 2 or 1500m",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MEMORY_LIMIT",
                |s| s.resources.memory_limit.clone(),
                "6Gi",
                "8Gi",
                "8Gi",
                Some((
                    "6GB",
                    "CLOACINA_TENANT_COMPILER_MEMORY_LIMIT: '6GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST",
                |s| format!("{:?}", s.build_caps.cpu_request),
                "None",
                "4",
                r#"Some("4")"#,
                Some((
                    "lots",
                    "CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST: 'lots' is not a valid quantity: it has no digits; a CPU quantity, for example 2 or 1500m",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT",
                |s| format!("{:?}", s.build_caps.cpu_limit),
                "None",
                "8",
                r#"Some("8")"#,
                Some((
                    "0",
                    "CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT: '0' is not a valid amount: it is zero; a CPU quantity, for example 2 or 1500m",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST",
                |s| format!("{:?}", s.build_caps.memory_request),
                "None",
                "12Gi",
                r#"Some("12Gi")"#,
                Some((
                    "12GB",
                    "CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST: '12GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT",
                |s| format!("{:?}", s.build_caps.memory_limit),
                "None",
                "16Gi",
                r#"Some("16Gi")"#,
                Some((
                    "16GB",
                    "CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT: '16GB' is not a valid quantity: the suffix is not one Kubernetes knows; a memory quantity, for example 6Gi",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S",
                |s| format!("{:?}", s.build_caps.timeout_s),
                "None",
                "3600",
                "Some(3600)",
                Some((
                    "0",
                    "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S: '0' is not above zero",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S",
                |s| format!("{:?}", s.build_caps.timeout_s),
                "None",
                "600",
                "Some(600)",
                Some((
                    "-1",
                    "CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S: '-1' is not a whole number",
                )),
            ),
            // A cap below its default.
            p(
                "CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT",
                |s| format!("{:?}", s.build_caps.memory_limit),
                "None",
                "6Gi",
                r#"Some("6Gi")"#,
                Some((
                    "4Gi",
                    "CLOACINA_TENANT_COMPILER_MAX_*: the default memory_limit '6Gi' is above its cap '4Gi'. A cap must be at least the default (CLOACINA_TENANT_COMPILER_CPU_REQUEST, _MEMORY_REQUEST, _CPU_LIMIT, _MEMORY_LIMIT, _BUILD_TIMEOUT_S), and a request at most its limit",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CACHE_SIZE",
                |s| s.cache_size.clone(),
                "8Gi",
                "16Gi",
                "16Gi",
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_HARDENED",
                |s| s.hardened.to_string(),
                "true",
                "OFF",
                "false",
                Some((
                    "Maybe",
                    "CLOACINA_TENANT_COMPILER_HARDENED: 'maybe' is not true or false",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_EGRESS",
                |s| format!("{:?}", s.crate_egress),
                "Internet",
                "ALL",
                "All",
                Some((
                    "Open",
                    "CLOACINA_TENANT_COMPILER_EGRESS: 'open' is not internet, all or none",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_EGRESS_CIDRS",
                |s| format!("{:?}", s.egress_cidrs),
                "[]",
                "10.9.0.0/24, ,203.0.113.7/32",
                r#"["10.9.0.0/24", "203.0.113.7/32"]"#,
                Some((
                    "10.0.0.0",
                    "CLOACINA_TENANT_COMPILER_EGRESS_CIDRS: '10.0.0.0' is not a CIDR block",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_DATABASE_CIDRS",
                |s| format!("{:?}", s.database_cidrs),
                "[]",
                "10.1.0.0/16",
                r#"["10.1.0.0/16"]"#,
                Some((
                    "10.0.0.0/40",
                    "CLOACINA_TENANT_COMPILER_DATABASE_CIDRS: '10.0.0.0/40' is not a CIDR block",
                )),
            ),
            p(
                "CLOACINA_AGENT_NETWORK",
                |s| format!("{:?}", s.docker_network),
                "None",
                "cloacina-net",
                r#"Some("cloacina-net")"#,
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_HOME_SIZE",
                |s| s.home_size.clone(),
                "4Gi",
                "8Gi",
                "8Gi",
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CACHE",
                |s| format!("{:?}", s.cache.kind),
                "Volume",
                "None",
                "None",
                Some((
                    "on",
                    "CLOACINA_TENANT_COMPILER_CACHE: 'on' is not none, volume or sccache",
                )),
            ),
            // sccache with no bucket.
            p(
                "CLOACINA_TENANT_COMPILER_CACHE",
                |s| format!("{:?}", s.cache.kind),
                "Volume",
                "volume",
                "Volume",
                Some((
                    "SCCACHE",
                    "CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET: not set. CLOACINA_TENANT_COMPILER_CACHE=sccache needs it",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE",
                |s| format!("{:?}", s.cache.access_mode),
                "ReadWriteOnce",
                "ReadWriteMany",
                "ReadWriteMany",
                Some((
                    "readwritemany",
                    "CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE: 'readwritemany' is not ReadWriteOnce or ReadWriteMany",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE",
                |s| s.cache.size.clone(),
                "20Gi",
                "1.5Ti",
                "1.5Ti",
                Some((
                    "20GB",
                    "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE: '20GB' is not a storage size above zero, for example 20Gi",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS",
                |s| format!("{:?}", s.cache.storage_class),
                "None",
                "fast-ssd",
                r#"Some("fast-ssd")"#,
                Some((
                    "Fast_SSD",
                    "CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS: 'Fast_SSD' is not a storage class name (lower-case letters, digits, '-' and '.')",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS",
                |s| format!("{:?}", s.python.platforms),
                "[]",
                "aarch64-linux, x86_64-linux,,aarch64-linux",
                r#"["aarch64-linux", "x86_64-linux"]"#,
                Some((
                    "riscv64-linux",
                    "CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS: 'riscv64-linux' is not one of aarch64-linux, x86_64-linux, aarch64-macos, x86_64-macos, x86_64-windows",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_VERSION",
                |s| format!("{:?}", s.python.version),
                "None",
                "3.12",
                r#"Some("3.12")"#,
                Some((
                    "3.x",
                    "CLOACINA_TENANT_COMPILER_PYTHON_VERSION: '3.x' is not major.minor, for example 3.11",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL",
                |s| format!("{:?}", s.python.index_url),
                "None",
                "https://pypi.example/simple",
                r#"Some("https://pypi.example/simple")"#,
                None,
            ),
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR",
                |s| format!("{:?}", s.python.wheel_dir),
                "None",
                "/wheels",
                r#"Some("/wheels")"#,
                Some((
                    "wheels",
                    "CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR: 'wheels' is not an absolute path",
                )),
            ),
            Pin {
                context: &[("CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR", "/wheels")],
                ..p(
                    "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE",
                    |s| s.python.offline.to_string(),
                    "false",
                    "Yes",
                    "true",
                    Some((
                        "maybe",
                        "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE: 'maybe' is not true or false",
                    )),
                )
            },
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR",
                |s| format!("{:?}", s.python.uv_cache_dir),
                "None",
                "/cache/uv",
                r#"Some("/cache/uv")"#,
                Some((
                    "cache",
                    "CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR: 'cache' is not an absolute path",
                )),
            ),
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE",
                |s| s.python.cache_size.clone(),
                "4Gi",
                "2Gi",
                "2Gi",
                None,
            ),
            // Hardened and offline with no wheel folder.
            p(
                "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE",
                |s| s.python.offline.to_string(),
                "false",
                "0",
                "false",
                Some((
                    "true",
                    "CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE: a hardened tenant compiler starts with an empty uv cache, so offline it needs CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR (a folder of wheels in the image)",
                )),
            ),
        ]
    }

    /// Reads the settings with builds on and the given pairs. The first pair
    /// of a key wins.
    fn read_pairs(
        pairs: Vec<(&'static str, &'static str)>,
    ) -> Result<Option<CompilerSettings>, String> {
        CompilerSettings::from_lookup(URL, move |k| {
            std::iter::once(("CLOACINA_TENANT_COMPILERS", "true"))
                .chain(pairs.iter().copied())
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        })
    }

    /// Each setting has its default with no value or a value of spaces. It
    /// has its value when the value is valid, and its full error when not.
    #[test]
    fn each_setting_has_its_default_its_value_and_its_error() {
        let mut wrong = Vec::new();
        for pin in pins() {
            let s = read_pairs(vec![]).unwrap().unwrap();
            assert_eq!((pin.field)(&s), pin.default, "{} default", pin.key);
            let s = read_pairs(vec![(pin.key, "   ")]).unwrap().unwrap();
            assert_eq!((pin.field)(&s), pin.default, "{} empty", pin.key);
            let mut pairs = vec![(pin.key, pin.valid)];
            pairs.extend_from_slice(pin.context);
            let s = read_pairs(pairs)
                .unwrap_or_else(|e| panic!("{}: {e}", pin.key))
                .unwrap();
            assert_eq!((pin.field)(&s), pin.read, "{}={}", pin.key, pin.valid);
            if let Some((value, error)) = pin.invalid {
                let err = read_pairs(vec![(pin.key, value)]).unwrap_err();
                if err != error {
                    wrong.push(format!("{} {value:?} => {err:?}", pin.key));
                }
            }
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    /// With two invalid values, the error is the error of the setting that the
    /// function reads first.
    #[test]
    fn the_first_invalid_setting_gives_the_error() {
        let invalid: Vec<_> = pins()
            .into_iter()
            .filter_map(|pin| pin.invalid.map(|(value, error)| (pin.key, value, error)))
            .collect();
        for (i, (first_key, first_value, first_error)) in invalid.iter().enumerate() {
            for (later_key, later_value, _) in &invalid[i + 1..] {
                if first_key == later_key {
                    continue;
                }
                let err = read_pairs(vec![(first_key, first_value), (later_key, later_value)])
                    .unwrap_err();
                assert_eq!(&err, first_error, "{first_key} before {later_key}");
            }
        }
    }

    /// `CLOACINA_TENANT_COMPILERS` switches the builds on. The function trims
    /// its value and reads it with no case. The error shows the value in lower
    /// case.
    #[test]
    fn the_switch_of_the_builds_is_a_flag() {
        for on in ["true", " TRUE ", "1", "yes", "On"] {
            let s = CompilerSettings::from_lookup(URL, move |k| {
                (k == "CLOACINA_TENANT_COMPILERS").then(|| on.to_string())
            });
            assert!(s.unwrap().is_some(), "{on}");
        }
        for off in ["false", "0", "No", "off", "  "] {
            let s = CompilerSettings::from_lookup(URL, move |k| {
                (k == "CLOACINA_TENANT_COMPILERS").then(|| off.to_string())
            });
            assert!(s.unwrap().is_none(), "{off}");
        }
        // Builds off: no other setting is read, so an invalid one is no error.
        let s = CompilerSettings::from_lookup(URL, |k| {
            (k == "CLOACINA_TENANT_COMPILER_MAX_BUILDS").then(|| "many".to_string())
        });
        assert!(s.unwrap().is_none());
        let err = CompilerSettings::from_lookup(URL, |k| {
            (k == "CLOACINA_TENANT_COMPILERS").then(|| "MAYBE".to_string())
        })
        .unwrap_err();
        assert_eq!(
            err,
            "CLOACINA_TENANT_COMPILERS: 'maybe' is not true or false"
        );
    }

    // -- the build cache sccache (CLOACINA-T-1411) ---------------------------

    const SCCACHE_KEYS: &[(&str, &str)] = &[
        ("CLOACINA_TENANT_COMPILERS", "true"),
        ("CLOACINA_TENANT_COMPILER_CACHE", "sccache"),
        ("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
        (
            "CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT",
            "https://s3.example.com",
        ),
        (
            "CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
            "AKIDEXAMPLE",
        ),
        (
            "CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY",
            "sccache-secret",
        ),
    ];

    fn sccache_settings_of(pairs: &'static [(&'static str, &'static str)]) -> CompilerSettings {
        CompilerSettings::from_lookup(URL, lookup(pairs))
            .unwrap()
            .unwrap()
    }

    /// The settings of the bucket, with the defaults: the region `auto` with an
    /// endpoint, and the key prefix `cloacina`. The debug output does not show the
    /// keys.
    #[test]
    fn sccache_settings_are_read_with_their_defaults() {
        let s = sccache_settings_of(SCCACHE_KEYS);
        assert_eq!(s.cache.kind, CacheKind::Sccache);
        assert!(!s.uses_cache_claim());
        let sc = s.cache.sccache.clone().unwrap();
        assert_eq!(sc.bucket, "build-cache");
        assert_eq!(sc.endpoint.as_deref(), Some("https://s3.example.com"));
        assert_eq!(sc.region, "auto");
        assert_eq!(sc.key_prefix, "cloacina");
        assert_eq!(sc.access_key_id, "AKIDEXAMPLE");
        assert_eq!(sc.secret_access_key, "sccache-secret");
        let printed = format!("{s:?}");
        assert!(
            !printed.contains("sccache-secret") && !printed.contains("AKIDEXAMPLE"),
            "{printed}"
        );

        let s = sccache_settings_of(&[
            ("CLOACINA_TENANT_COMPILERS", "true"),
            ("CLOACINA_TENANT_COMPILER_CACHE", "sccache"),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_REGION", "eu-west-1"),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "ci/builds"),
            (
                "CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
                "AKIDEXAMPLE",
            ),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY", "s"),
        ]);
        let sc = s.cache.sccache.unwrap();
        assert_eq!(sc.endpoint, None);
        assert_eq!(sc.region, "eu-west-1");
        assert_eq!(sc.key_prefix, "ci/builds");

        // The sccache settings are read only with the cache sccache.
        let s = sccache_settings_of(&[
            ("CLOACINA_TENANT_COMPILERS", "true"),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET", "build-cache"),
        ]);
        assert_eq!(s.cache.kind, CacheKind::Volume);
        assert!(s.cache.sccache.is_none());
    }

    /// A missing or unusable sccache setting stops the server, and the error names
    /// the setting.
    #[test]
    fn sccache_settings_that_cannot_be_used_are_refused() {
        let without = |missing: &str| {
            CompilerSettings::from_lookup(URL, |k| {
                (k != missing)
                    .then(|| SCCACHE_KEYS.iter().find(|(n, _)| *n == k))
                    .flatten()
                    .map(|(_, v)| v.to_string())
            })
            .unwrap_err()
        };
        for missing in [
            "CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET",
            "CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID",
            "CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY",
        ] {
            let err = without(missing);
            assert!(err.starts_with(missing), "{err}");
            assert!(err.contains("not set"), "{err}");
        }
        // No endpoint and no region.
        let err = without("CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT");
        assert!(
            err.starts_with("CLOACINA_TENANT_COMPILER_SCCACHE_REGION"),
            "{err}"
        );
        let with_value = |key: &'static str, value: &'static str| {
            CompilerSettings::from_lookup(URL, move |k| {
                if k == key {
                    Some(value.to_string())
                } else {
                    SCCACHE_KEYS
                        .iter()
                        .find(|(n, _)| *n == k)
                        .map(|(_, v)| v.to_string())
                }
            })
            .unwrap_err()
        };
        for (key, value) in [
            (
                "CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT",
                "s3.example.com",
            ),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "/cloacina"),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "cloacina/"),
            ("CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX", "a b"),
        ] {
            let err = with_value(key, value);
            assert!(err.starts_with(key), "{key}={value}: {err}");
        }
    }

    /// sccache needs single trust; the other caches do not.
    #[test]
    fn sccache_is_refused_without_single_trust() {
        let s = sccache_settings_of(SCCACHE_KEYS);
        let err = s.check_trust(false).unwrap_err();
        assert!(err.starts_with("CLOACINA_TENANT_COMPILER_CACHE"), "{err}");
        assert!(err.contains("single trust"), "{err}");
        assert!(err.contains("another tenant"), "{err}");
        s.check_trust(true).unwrap();
        for kind in [CacheKind::None, CacheKind::Volume] {
            let mut s = settings();
            s.cache.kind = kind;
            s.check_trust(false).unwrap();
        }
    }

    /// The Job of a build with sccache. The env has the wrapper, the bucket and
    /// the key prefix of the tenant. The keys come only from the copy of the
    /// Secret in the tenant namespace. The cargo home and the target directory are
    /// on emptyDirs.
    #[test]
    fn an_sccache_job_gets_the_wrapper_the_bucket_and_the_keys_from_the_secret() {
        let s = sccache_settings_of(SCCACHE_KEYS);
        let m = job(&s);
        assert_eq!(env_value(&m, "RUSTC_WRAPPER"), "sccache");
        assert_eq!(env_value(&m, "SCCACHE_BUCKET"), "build-cache");
        assert_eq!(env_value(&m, "SCCACHE_ENDPOINT"), "https://s3.example.com");
        assert_eq!(env_value(&m, "SCCACHE_REGION"), "auto");
        assert_eq!(env_value(&m, "SCCACHE_S3_KEY_PREFIX"), "cloacina/acme");
        assert_eq!(env_value(&m, "CLOACINA_COMPILER_SCCACHE"), "true");
        for (name, key) in [
            ("AWS_ACCESS_KEY_ID", SCCACHE_SECRET_ACCESS_KEY_ID),
            ("AWS_SECRET_ACCESS_KEY", SCCACHE_SECRET_SECRET_ACCESS_KEY),
        ] {
            let e = env_of(&m).into_iter().find(|e| e["name"] == name).unwrap();
            assert_eq!(
                e["valueFrom"]["secretKeyRef"],
                serde_json::json!({ "name": SCCACHE_SECRET_NAME, "key": key })
            );
        }
        let text = m.to_string();
        assert!(
            !text.contains("sccache-secret") && !text.contains("AKIDEXAMPLE"),
            "a key is in the pod spec"
        );
        assert_eq!(
            mounts_of(&m),
            [
                ("home", "/var/cloacina/home"),
                ("cargo-home", "/var/cloacina/cargo"),
                ("target", "/workspace/target"),
                ("tmp", "/tmp"),
                ("uv-cache", "/var/cloacina/uv-cache"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        let typed: k8s_openapi::api::batch::v1::Job = serde_json::from_value(m.clone()).unwrap();
        assert_eq!(serde_json::to_value(&typed).unwrap(), m);

        // The other caches: none of it.
        for kind in [CacheKind::None, CacheKind::Volume] {
            let mut s = settings();
            s.cache.kind = kind;
            let names: Vec<_> = env_of(&job(&s))
                .into_iter()
                .map(|e| e["name"].as_str().unwrap().to_string())
                .collect();
            for name in [
                "RUSTC_WRAPPER",
                "SCCACHE_BUCKET",
                "CLOACINA_COMPILER_SCCACHE",
                "AWS_ACCESS_KEY_ID",
            ] {
                assert!(!names.iter().any(|n| n == name), "{kind:?}: {name}");
            }
        }
    }

    /// A start copies the keys into the tenant namespace. A removal writes empty
    /// values over them.
    #[tokio::test]
    async fn sccache_keys_are_copied_to_the_tenant_and_blanked_at_removal() {
        let ops = Arc::new(FakeKube::default());
        let b = builds(ops.clone(), sccache_settings_of(SCCACHE_KEYS));
        b.start(&start("acme", package(), true)).await.unwrap();
        let applied = ops.applied.lock().unwrap().clone();
        let secret = applied
            .iter()
            .find(|a| a.0 == KubeKind::Secret && a.2 == SCCACHE_SECRET_NAME)
            .expect("the sccache Secret");
        assert_eq!(secret.1, "cloacina-tenant-acme");
        assert_eq!(
            secret.3["stringData"],
            serde_json::json!({
                SCCACHE_SECRET_ACCESS_KEY_ID: "AKIDEXAMPLE",
                SCCACHE_SECRET_SECRET_ACCESS_KEY: "sccache-secret",
            })
        );
        assert_eq!(*ops.claims_made.lock().unwrap(), 0, "no cache claim");

        b.remove("acme").await.unwrap();
        assert!(
            ops.patches
                .lock()
                .unwrap()
                .contains(&empty_sccache_secret_patch())
        );

        // Another cache: no sccache Secret.
        let ops = Arc::new(FakeKube::default());
        builds(ops.clone(), settings())
            .start(&start("acme", package(), true))
            .await
            .unwrap();
        assert!(
            !ops.applied
                .lock()
                .unwrap()
                .iter()
                .any(|a| a.2 == SCCACHE_SECRET_NAME)
        );
    }

    #[test]
    fn the_database_port_is_read_from_the_url() {
        assert_eq!(database_port("postgres://u:p@db:6432/c"), 6432);
        assert_eq!(database_port("postgres://u:p@db/c"), 5432);
        assert_eq!(
            database_port("postgresql://u:p%40x@db.example:5433/c?sslmode=require"),
            5433
        );
        assert_eq!(database_port("postgres://u:p@[2001:db8::1]:7000/c"), 7000);
        assert_eq!(database_port("postgres://db"), 5432);
    }

    // -- the Docker side (CLOACINA-T-1410) -----------------------------------

    #[derive(Default)]
    struct FakeDocker {
        containers: Mutex<Vec<BuildContainer>>,
        ends: Mutex<HashMap<String, ContainerEnd>>,
        started: Mutex<Vec<CompilerContainer>>,
        removed: Mutex<Vec<String>>,
    }

    impl FakeDocker {
        fn add(&self, id: &str, tenant: &str, build_id: Option<&str>, running: bool) {
            self.containers.lock().unwrap().push(BuildContainer {
                id: id.to_string(),
                tenant_id: tenant.to_string(),
                build_id: build_id.map(str::to_string),
                running,
            });
        }
    }

    #[async_trait]
    impl CompilerContainerOps for FakeDocker {
        async fn list_containers(&self) -> Result<Vec<BuildContainer>, ActuatorError> {
            Ok(self.containers.lock().unwrap().clone())
        }
        async fn container_end(&self, id: &str) -> Result<ContainerEnd, ActuatorError> {
            Ok(self.ends.lock().unwrap()[id])
        }
        async fn start_container(&self, spec: CompilerContainer) -> Result<(), ActuatorError> {
            let id = format!("c{}", self.started.lock().unwrap().len());
            self.add(&id, &spec.tenant_id, Some(&spec.build_id.clone()), true);
            self.started.lock().unwrap().push(spec);
            Ok(())
        }
        async fn remove_container(&self, id: &str) -> Result<(), ActuatorError> {
            self.removed.lock().unwrap().push(id.to_string());
            self.containers.lock().unwrap().retain(|c| c.id != id);
            Ok(())
        }
    }

    fn docker(
        ops: Arc<FakeDocker>,
        settings: CompilerSettings,
    ) -> (DockerBuilds, Arc<FakeCredentials>) {
        let credentials = Arc::new(FakeCredentials::default());
        (
            DockerBuilds::new(ops, settings, credentials.clone()),
            credentials,
        )
    }

    /// One container for each build, with the labels, `--build-id`, the build
    /// role URL and the cache volume of the tenant. A second build of the tenant
    /// while the first runs gets the same URL.
    #[tokio::test]
    async fn docker_runs_one_container_per_build() {
        let ops = Arc::new(FakeDocker::default());
        let mut s = python_settings();
        s.cache.kind = CacheKind::Volume;
        s.docker_network = Some("cloacina-net".to_string());
        let (d, credentials) = docker(ops.clone(), s);

        d.start(&start("acme", package(), true)).await.unwrap();
        d.start(&start(
            "acme",
            BuildRun::Maintenance { limits: vec![] },
            false,
        ))
        .await
        .unwrap();
        let started = ops.started.lock().unwrap().clone();
        assert_eq!(started.len(), 2);
        assert_eq!(credentials.issued.lock().unwrap().len(), 1);
        let c = &started[0];
        assert_eq!(c.tenant_id, "acme");
        assert_eq!(c.build_id, ID);
        assert_eq!(started[1].build_id, MAINTENANCE);
        assert_eq!(c.args[..2], ["--build-id".to_string(), ID.to_string()]);
        assert_eq!(started[1].args[0], "--maintenance");
        assert_eq!(pair(&c.args, "--tenant-schema"), "acme");
        assert_eq!(
            pair(&c.args, "--cargo-target-dir"),
            "/var/cloacina/cache/target/acme_etl"
        );
        assert!(
            !c.args.iter().any(|a| a == "--home"),
            "the image's own filesystem"
        );
        assert_eq!(c.network.as_deref(), Some("cloacina-net"));
        // CLOACINA-T-1498: each build container has its own pids limit.
        assert_eq!(c.pids_limit, DOCKER_BUILD_PIDS_LIMIT);
        assert_eq!(started[1].pids_limit, DOCKER_BUILD_PIDS_LIMIT);
        assert_eq!(
            c.volume,
            Some((
                "cloacina-compiler-cache-acme".to_string(),
                "/var/cloacina/cache".to_string()
            ))
        );
        let url = c
            .env
            .iter()
            .find(|e| e.starts_with("DATABASE_URL="))
            .unwrap();
        assert!(url.contains("buildpw1") && !url.contains("s3cret"), "{url}");
        assert_eq!(
            started[1]
                .env
                .iter()
                .find(|e| e.starts_with("DATABASE_URL=")),
            Some(url)
        );
        assert!(
            c.env
                .contains(&"CARGO_HOME=/var/cloacina/cache/cargo".to_string())
        );
        assert!(
            c.env
                .iter()
                .any(|e| e.starts_with("CLOACINA_COMPILER_PYTHON_INDEX_URL="))
        );

        // Cache `none`: no volume, the image's own target folder.
        let ops = Arc::new(FakeDocker::default());
        let mut s = settings();
        s.cache.kind = CacheKind::None;
        let (d, _) = docker(ops.clone(), s);
        d.start(&start("acme", package(), true)).await.unwrap();
        let c = ops.started.lock().unwrap()[0].clone();
        assert_eq!(c.volume, None);
        assert_eq!(pair(&c.args, "--cargo-target-dir"), "/workspace/target");
        assert!(!c.env.iter().any(|e| e.starts_with("CARGO_HOME=")));

        // A new password when the tenant has no live build.
        let (d, credentials) = docker(Arc::new(FakeDocker::default()), settings());
        d.start(&start("acme", package(), true)).await.unwrap();
        d.start(&start("acme", package(), true)).await.unwrap();
        assert_eq!(credentials.issued.lock().unwrap().len(), 2);
        // A server that started again has no URL: it issues one.
        let (d, credentials) = docker(Arc::new(FakeDocker::default()), settings());
        d.start(&start("acme", package(), false)).await.unwrap();
        assert_eq!(credentials.issued.lock().unwrap().len(), 1);
    }

    /// CLOACINA-T-1411: a Docker build with sccache gets the wrapper, the bucket,
    /// the key prefix of the tenant and the keys in its environment. It gets no
    /// cache volume.
    #[tokio::test]
    async fn docker_builds_with_sccache_get_the_bucket_and_the_keys() {
        let ops = Arc::new(FakeDocker::default());
        let (d, _) = docker(ops.clone(), sccache_settings_of(SCCACHE_KEYS));
        d.start(&start("acme", package(), true)).await.unwrap();
        let c = ops.started.lock().unwrap()[0].clone();
        assert_eq!(c.volume, None);
        assert_eq!(pair(&c.args, "--cargo-target-dir"), "/workspace/target");
        for e in [
            "RUSTC_WRAPPER=sccache",
            "SCCACHE_BUCKET=build-cache",
            "SCCACHE_ENDPOINT=https://s3.example.com",
            "SCCACHE_REGION=auto",
            "SCCACHE_S3_KEY_PREFIX=cloacina/acme",
            "CLOACINA_COMPILER_SCCACHE=true",
            "AWS_ACCESS_KEY_ID=AKIDEXAMPLE",
            "AWS_SECRET_ACCESS_KEY=sccache-secret",
        ] {
            assert!(c.env.contains(&e.to_string()), "{e}: {:?}", c.env);
        }

        let ops = Arc::new(FakeDocker::default());
        let (d, _) = docker(ops.clone(), settings());
        d.start(&start("acme", package(), true)).await.unwrap();
        let c = ops.started.lock().unwrap()[0].clone();
        assert!(
            !c.env
                .iter()
                .any(|e| e.starts_with("RUSTC_WRAPPER=") || e.starts_with("AWS_"))
        );
    }

    /// The build side reads an exited container as it reads an ended Job:
    /// OOMKilled, a non-zero exit, exit 0. A running container is live. The old
    /// compiler (no build id) is not a build.
    #[tokio::test]
    async fn docker_reads_how_each_container_ended() {
        let ops = Arc::new(FakeDocker::default());
        let ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
        ops.add("run", "acme", Some(&ids[0].to_string()), true);
        ops.add("oom", "acme", Some(&ids[1].to_string()), false);
        ops.add("bad", "acme", Some(&ids[2].to_string()), false);
        ops.add("ok", "acme", Some(&ids[3].to_string()), false);
        ops.add("maint", "acme", Some(MAINTENANCE), true);
        ops.add("old", "acme", None, true);
        {
            let mut ends = ops.ends.lock().unwrap();
            ends.insert(
                "oom".into(),
                ContainerEnd {
                    exit_code: 137,
                    oom_killed: true,
                },
            );
            ends.insert(
                "bad".into(),
                ContainerEnd {
                    exit_code: 1,
                    oom_killed: false,
                },
            );
            ends.insert(
                "ok".into(),
                ContainerEnd {
                    exit_code: 0,
                    oom_killed: false,
                },
            );
        }
        let (d, _) = docker(ops.clone(), settings());
        let list = d.list().await.unwrap();
        assert_eq!(list.len(), 5);
        assert!(list[0].is_running());
        assert_eq!(list[0].package_id, Some(ids[0]));
        assert_eq!(
            list[1].state,
            BuildState::Failed {
                kind: FailureKind::Oom,
                detail: "OOMKilled (exit 137)".to_string()
            }
        );
        assert_eq!(
            list[2].state,
            BuildState::Failed {
                kind: FailureKind::Exit,
                detail: "exit 1".to_string()
            }
        );
        assert_eq!(list[3].state, BuildState::Succeeded);
        assert_eq!(list[4].package_id, None);

        d.delete(&list[1]).await.unwrap();
        assert_eq!(*ops.removed.lock().unwrap(), ["oom"]);
    }

    /// At the upgrade, the compiler containers without a build id go, and the
    /// build containers stay. A tenant removal removes all containers of that
    /// tenant.
    #[tokio::test]
    async fn docker_removes_the_old_compilers_and_a_removed_tenants_builds() {
        let ops = Arc::new(FakeDocker::default());
        ops.add("old-acme", "acme", None, true);
        ops.add("old-beta", "beta", None, true);
        ops.add("build-acme", "acme", Some(ID), true);
        ops.add("build-beta", "beta", Some(ID), true);
        let (d, _) = docker(ops.clone(), settings());

        d.remove_old("acme").await.unwrap();
        assert_eq!(*ops.removed.lock().unwrap(), ["old-acme"]);

        d.remove("beta").await.unwrap();
        let left: Vec<String> = ops
            .containers
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(left, ["build-acme"]);
        d.remove("beta").await.unwrap();
    }
}
