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

//! The watch of the tenants file (CLOACINA-T-1515, design CLOACINA-D-0023,
//! section 3.2).
//!
//! The server reads the file every `--tenants-file-poll-s` seconds and
//! computes the SHA-256 digest of its content. A new digest starts a check
//! and an apply; the same digest does nothing. The read goes through the
//! symlinks of the path. Thus the server sees a Kubernetes ConfigMap update:
//! the kubelet writes a new `..<time>` directory and moves the `..data`
//! symlink to it. A change never restarts the server.
//!
//! Each replica reads the file. One replica at a time applies it, under the
//! advisory lock [`TENANTS_FILE_LOCK_KEY`].

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::AppState;
use crate::autoscaler::limit::{NO_ANSWER, STEP_LIMIT, StepLimit};

use super::reconcile::{self, Outcome};

/// The Postgres advisory lock of the tenants file apply. It encodes the task
/// and the initiative (`1515`, `0708`), as the fleet lock does
/// (`autoscaler/leader.rs`, `FLEET_CONTROL_LOCK_KEY`). Its own key, so the
/// apply and the fleet loop do not wait for each other.
pub const TENANTS_FILE_LOCK_KEY: i64 = 15_150_708;

/// The default of `--tenants-file-poll-s`.
pub const DEFAULT_POLL_SECONDS: u64 = 30;

/// The tenants file of this server: `--tenants-file` and
/// `--tenants-file-poll-s`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantsFileConfig {
    /// The path of the tenants file (`--tenants-file`).
    pub path: PathBuf,
    /// The time between two reads of the file (`--tenants-file-poll-s`).
    pub poll: Duration,
}

impl TenantsFileConfig {
    /// The setting of the flags. The function refuses a poll of 0 seconds.
    ///
    /// # Errors
    ///
    /// Returns a message when `poll_seconds` is 0.
    pub fn new(path: PathBuf, poll_seconds: u64) -> Result<Self, String> {
        if poll_seconds == 0 {
            return Err("--tenants-file-poll-s must be at least 1".to_string());
        }
        Ok(Self {
            path,
            poll: Duration::from_secs(poll_seconds),
        })
    }
}

static CONFIG: OnceLock<TenantsFileConfig> = OnceLock::new();

/// Set the tenants file of this process. `main` calls it before
/// [`crate::run`]. A second call changes nothing.
pub fn configure(config: TenantsFileConfig) {
    let _ = CONFIG.set(config);
}

/// The tenants file of this process, if the server has one.
pub fn configured() -> Option<&'static TenantsFileConfig> {
    CONFIG.get()
}

static LAST_READ: Mutex<Option<String>> = Mutex::new(None);

/// The digest of the file at the last read of this process.
pub fn last_read_digest() -> Option<String> {
    LAST_READ.lock().map(|d| d.clone()).unwrap_or_default()
}

/// The SHA-256 digest of `bytes`, as lowercase hex.
pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Read the file at `path`, through its symlinks. Returns the content and
/// its digest.
///
/// # Errors
///
/// Returns the I/O error when the read of the file fails.
pub fn read(path: &Path) -> std::io::Result<(Vec<u8>, String)> {
    let bytes = std::fs::read(path)?;
    let digest = digest(&bytes);
    Ok((bytes, digest))
}

/// What the watch has handled: the digest of the last file that needs no
/// new pass. The next read tries a file again when its apply failed for a
/// tenant, or when another replica held the lock.
#[derive(Debug)]
pub struct Watch {
    handled: Option<String>,
    /// The digest of the file whose member rules this replica has checked
    /// (CLOACINA-T-1521).
    members: Option<String>,
    /// The time limit of each step of a pass (CLOACINA-T-1726).
    limit: StepLimit,
}

impl Default for Watch {
    fn default() -> Self {
        Self::with_limit(STEP_LIMIT)
    }
}

impl Watch {
    /// A watch that has handled nothing. `limit` is the time limit of each
    /// step of a pass.
    pub fn with_limit(limit: Duration) -> Self {
        Self {
            handled: None,
            members: None,
            limit: StepLimit::of_loop("tenants file", limit),
        }
    }

    /// True when the file of `digest` needs a pass.
    pub fn needs_pass(&self, digest: &str) -> bool {
        self.handled.as_deref() != Some(digest)
    }

    /// Note the outcome of a pass over the file of `digest`. `None`: another
    /// replica held the lock.
    pub fn note(&mut self, digest: &str, outcome: Option<&Outcome>) {
        if outcome.is_some_and(Outcome::is_final) {
            self.handled = Some(digest.to_string());
        }
    }
}

/// One read of the file, and a pass when its digest is new. Then the member
/// rules of a new digest go into the OIDC allowlist of this replica
/// (CLOACINA-T-1521). The function gives a read error back; the watch keeps
/// its state.
///
/// # Errors
///
/// Returns the I/O error when the read of the file fails.
pub async fn read_and_apply(
    state: &AppState,
    path: &Path,
    watch: &mut Watch,
) -> std::io::Result<Option<Outcome>> {
    let (bytes, digest) = read(path)?;
    if let Ok(mut last) = LAST_READ.lock() {
        *last = Some(digest.clone());
    }
    let outcome = if watch.needs_pass(&digest) {
        let outcome = pass_under_lock(state, &bytes, &digest, &watch.limit).await;
        watch.note(&digest, outcome.as_ref());
        outcome
    } else {
        None
    };
    // CLOACINA-T-1521: the member rules are in the memory of this replica.
    // Each replica installs them, after the pass, also when another replica
    // applied the file or the database has it applied already (a restart).
    if watch.members.as_deref() != Some(digest.as_str()) {
        let install = reconcile::install_members(state, &bytes);
        let installed = watch.limit.run("member rules", install).await;
        match installed.unwrap_or_else(|| Err(NO_ANSWER.to_string())) {
            Ok(_) => watch.members = Some(digest),
            Err(e) => warn!(
                error = %e,
                "tenants file: member rules not installed; trying again at the next read"
            ),
        }
    }
    Ok(outcome)
}

/// [`reconcile::pass`] under the advisory lock. `None`: another replica holds
/// the lock, or the server could not reach Postgres.
#[cfg(feature = "postgres")]
async fn pass_under_lock(
    state: &AppState,
    bytes: &[u8],
    digest: &str,
    limit: &StepLimit,
) -> Option<Outcome> {
    crate::autoscaler::leader::with_advisory_leadership(
        &state.database,
        TENANTS_FILE_LOCK_KEY,
        "tenants file",
        || reconcile::pass(state, bytes, digest, limit),
    )
    .await
}

#[cfg(not(feature = "postgres"))]
async fn pass_under_lock(
    _state: &AppState,
    _bytes: &[u8],
    _digest: &str,
    _limit: &StepLimit,
) -> Option<Outcome> {
    warn!("the tenants file needs Postgres; nothing applied");
    None
}

/// Read the file once at start, after the migrations and before the server
/// listens, and then every poll. A file that the server cannot read at start
/// stops the start: the flag says that a file is there. A file that is not
/// valid does not stop it: the server applies nothing and reports the errors.
///
/// # Errors
///
/// Returns an error when the first read of the file fails.
pub async fn start(
    state: AppState,
    config: TenantsFileConfig,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let mut watch = Watch::default();
    read_and_apply(&state, &config.path, &mut watch)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "--tenants-file: cannot read '{}': {e}",
                config.path.display()
            )
        })?;
    info!(
        path = %config.path.display(),
        poll_s = config.poll.as_secs(),
        "tenants file watch started"
    );
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(config.poll);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick of an interval is at once; the start read did it.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if let Err(e) = read_and_apply(&state, &config.path, &mut watch).await {
                        warn!(
                            path = %config.path.display(),
                            error = %e,
                            "tenants file not read; the last applied file stays in force"
                        );
                    }
                }
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });
    Ok(())
}
