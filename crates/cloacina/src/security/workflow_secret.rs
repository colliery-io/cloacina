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

//! The value of a workflow secret, read from its mounted files
//! (CLOACINA-T-1518, design CLOACINA-D-0023, section 3.6).
//!
//! A workflow secret is a Kubernetes Secret. The actuator mounts it in each
//! pod of the tenant at `<root>/<name>/`, one file per key of the Secret.
//! The agent reads the files when it starts a task, and a single-trust
//! server reads them when a task in its process asks. The server never reads
//! the Secret through the Kubernetes API.
//!
//! The value has the shape of a stored secret's value, so `ctx.secret(name)`
//! returns the same type for both: a map of field name to text. Each file is
//! one field: the file name is the field name, and the content is the field
//! value, byte for byte (no trim). A file that is not UTF-8 text fails the
//! read. The read skips the entries that Kubernetes adds to a Secret volume
//! (`..data` and the timestamped directory) and any directory.
//!
//! The values are plain `String`s. Nothing zeroizes them: as for a stored
//! secret, the process frees the memory of a value and does not clear it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The directory of the workflow secret mounts, one directory per secret
/// below it. Not the root of the pool Secrets (`/var/run/cloacina/secrets`).
pub const WORKFLOW_SECRETS_ROOT: &str = "/var/run/cloacina/workflow-secrets";

/// The variable that moves [`WORKFLOW_SECRETS_ROOT`]: for an agent run by
/// hand, or a single-trust server, whose files are in another place.
pub const WORKFLOW_SECRETS_DIR_ENV: &str = "CLOACINA_WORKFLOW_SECRETS_DIR";

/// The root that this process reads: [`WORKFLOW_SECRETS_DIR_ENV`] when set
/// and not empty, else [`WORKFLOW_SECRETS_ROOT`].
pub fn workflow_secrets_root() -> PathBuf {
    std::env::var(WORKFLOW_SECRETS_DIR_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(WORKFLOW_SECRETS_ROOT))
}

/// Why the read of a workflow secret failed. Each message names the secret and a
/// path or a file name; none holds a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowSecretReadError {
    /// The name cannot be a directory name below the root.
    #[error("workflow secret '{0}' is not a valid name")]
    BadName(String),
    /// The directory of the secret is not there.
    #[error(
        "workflow secret '{name}' is not available: no directory {path} (the Secret of the \
         tenants file is not mounted in this pod or process)"
    )]
    Missing {
        /// The name of the secret.
        name: String,
        /// The path of the directory that is not there.
        path: String,
    },
    /// The read of a file of the secret failed.
    #[error("workflow secret '{name}' is not available: {path} could not be read: {reason}")]
    Unreadable {
        /// The name of the secret.
        name: String,
        /// The path of the directory or the file that does not read.
        path: String,
        /// The kind of the I/O error, as text.
        reason: String,
    },
    /// A file of the secret is not UTF-8 text.
    #[error(
        "workflow secret '{name}' is not available: the key '{key}' is not UTF-8 text \
         (ctx.secret gives text fields)"
    )]
    NotText {
        /// The name of the secret.
        name: String,
        /// The key: the name of the file that is not UTF-8.
        key: String,
    },
}

/// Whether `name` is safe as one directory name below the root: not empty,
/// at most 253 bytes, only `[A-Za-z0-9._-]`, and not `.` or `..`.
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The directory of the workflow secret `name` below `root`.
///
/// # Errors
///
/// Returns `WorkflowSecretReadError::BadName` when `name` is not a safe
/// directory name.
pub(crate) fn workflow_secret_dir(
    root: &Path,
    name: &str,
) -> Result<PathBuf, WorkflowSecretReadError> {
    if !safe_name(name) {
        return Err(WorkflowSecretReadError::BadName(name.to_string()));
    }
    Ok(root.join(name))
}

/// Read the workflow secret `name` from `<root>/<name>/`: one field per
/// file. See the module doc for the rules.
///
/// # Errors
///
/// Returns `WorkflowSecretReadError::BadName` when `name` is not a safe
/// directory name. Returns `WorkflowSecretReadError::Missing` when the directory
/// is not there. Returns `WorkflowSecretReadError::Unreadable` when a read of
/// the directory or a file fails. Returns `WorkflowSecretReadError::NotText`
/// when a file is not UTF-8 text.
pub fn read_workflow_secret(
    root: &Path,
    name: &str,
) -> Result<BTreeMap<String, String>, WorkflowSecretReadError> {
    let dir = workflow_secret_dir(root, name)?;
    let unreadable = |path: &Path, e: std::io::Error| WorkflowSecretReadError::Unreadable {
        name: name.to_string(),
        path: path.display().to_string(),
        reason: e.kind().to_string(),
    };
    if !dir.is_dir() {
        return Err(WorkflowSecretReadError::Missing {
            name: name.to_string(),
            path: dir.display().to_string(),
        });
    }
    let mut fields = BTreeMap::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| unreadable(&dir, e))? {
        let entry = entry.map_err(|e| unreadable(&dir, e))?;
        let key = entry.file_name().to_string_lossy().into_owned();
        // `..data` and `..<timestamp>` are how Kubernetes swaps a Secret
        // volume; the keys are links into them.
        if key.starts_with("..") {
            continue;
        }
        let path = entry.path();
        // `metadata` follows the link of a key to its file.
        let meta = std::fs::metadata(&path).map_err(|e| unreadable(&path, e))?;
        if !meta.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|e| unreadable(&path, e))?;
        let value = String::from_utf8(bytes).map_err(|_| WorkflowSecretReadError::NotText {
            name: name.to_string(),
            key: key.clone(),
        })?;
        fields.insert(key, value);
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "canary-value-t1518\n";

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// Each file is one field, byte for byte; a Secret with several keys
    /// gives several fields (design open question 13).
    #[test]
    fn each_file_is_one_field_of_the_value() {
        let root = root();
        let dir = root.path().join("orders-db");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("password"), CANARY).unwrap();
        std::fs::write(dir.join("user"), "etl").unwrap();
        let value = read_workflow_secret(root.path(), "orders-db").unwrap();
        assert_eq!(
            value,
            BTreeMap::from([
                ("password".to_string(), CANARY.to_string()),
                ("user".to_string(), "etl".to_string()),
            ])
        );
    }

    /// The layout of a Kubernetes Secret volume: the keys are links into
    /// `..data`, which links to a timestamped directory.
    #[cfg(unix)]
    #[test]
    fn the_layout_of_a_secret_volume_gives_its_keys_only() {
        let root = root();
        let dir = root.path().join("orders-db");
        let stamp = dir.join("..2026_12_12_10_00_00.1");
        std::fs::create_dir_all(&stamp).unwrap();
        std::fs::write(stamp.join("password"), CANARY).unwrap();
        std::os::unix::fs::symlink("..2026_12_12_10_00_00.1", dir.join("..data")).unwrap();
        std::os::unix::fs::symlink("..data/password", dir.join("password")).unwrap();
        let value = read_workflow_secret(root.path(), "orders-db").unwrap();
        assert_eq!(
            value,
            BTreeMap::from([("password".to_string(), CANARY.to_string())])
        );
    }

    /// A missing directory names the secret and the path, not a value.
    #[test]
    fn a_missing_directory_names_the_secret_and_the_path() {
        let root = root();
        let err = read_workflow_secret(root.path(), "orders-db").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("orders-db"), "{text}");
        assert!(
            text.contains(&root.path().join("orders-db").display().to_string()),
            "{text}"
        );
        assert!(text.contains("not available"), "{text}");
    }

    /// A file that is not text fails the read; the message has the key and
    /// no byte of the file.
    #[test]
    fn a_file_that_is_not_text_fails_without_its_bytes() {
        let root = root();
        let dir = root.path().join("tls");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("key.der"), [0xff, 0xfe, 0x41]).unwrap();
        let err = read_workflow_secret(root.path(), "tls").unwrap_err();
        assert_eq!(
            err,
            WorkflowSecretReadError::NotText {
                name: "tls".into(),
                key: "key.der".into()
            }
        );
    }

    /// A name cannot leave the root.
    #[test]
    fn a_name_cannot_leave_the_root() {
        for name in ["", ".", "..", "../etc", "a/b"] {
            assert!(
                matches!(
                    read_workflow_secret(Path::new("/"), name),
                    Err(WorkflowSecretReadError::BadName(_))
                ),
                "{name:?}"
            );
        }
    }

    #[test]
    fn the_root_is_not_the_pool_secrets_root() {
        assert_ne!(WORKFLOW_SECRETS_ROOT, "/var/run/cloacina/secrets");
        assert!(!WORKFLOW_SECRETS_ROOT.starts_with("/var/run/cloacina/secrets/"));
    }
}
