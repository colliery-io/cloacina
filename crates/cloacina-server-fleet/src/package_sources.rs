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

//! The package sources of each tenant (CLOACINA-T-1483, COLLIERY-I-0707).
//!
//! A tenant admin sets the private git hosts, cargo registries and Python
//! index that the tenant's builds fetch from. The server keeps them in
//! `tenant_package_sources`. The fields that are not credentials are JSON.
//! The credentials are JSON that the server secrets key
//! (`CLOACINA_SECRET_KEK`) encrypts, bound to the tenant and the source name.
//! A source with only a URL has no credential and needs no key.
//!
//! Before each build on Kubernetes, the server writes the tenant's sources
//! into the Secret `PACKAGE_SOURCES_SECRET_NAME` of the tenant namespace
//! ([`secret_data`]). An operator can put the Secret
//! `OPERATOR_PACKAGE_SOURCES_SECRET_NAME` in the namespace, in the same
//! shape. The fetch step of the build then reads it in place of the server's.
//!
//! The settings of the server serve the tenant `public` only. The Python
//! index URL of the server (`CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL`) is
//! the index of `public` when `public` sets none. No other tenant gets it.
//!
//! No credential goes into a log, an error or an answer. The `Debug` form of
//! each type here hides them. An error names a source and a field, never a
//! value.
//!
//! ## The shape of the Secret
//!
//! Each key below is always present. An empty value means none.
//!
//! - `git-credentials`: a git credential store file, one line per `git_https`
//!   source: `https://<user>:<token>@<host>`, the user and the token
//!   percent-encoded.
//! - `known_hosts`: the `known_hosts` lines of each `git_ssh` source.
//! - `cargo-config.toml`: a cargo configuration with one
//!   `[registries.<name>]` table (`index`) per `cargo_registry` source, and
//!   `[net] git-fetch-with-cli = true` when the tenant has a git source.
//! - `cargo-credentials.toml`: a cargo credentials file with one
//!   `[registries.<name>]` table (`token`) per registry that has a token.
//! - `python-index-url`: the URL of the Python index, with the user name and
//!   the password in it.
//!
//! And one key per `git_ssh` source: `ssh-key-<host>`, its private key.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use cloacina_api_types::{PackageSourceInfo, PackageSourceKind, SetPackageSourceRequest};

/// The tenant that the settings of the server serve.
pub(crate) const PUBLIC_TENANT: &str = "public";
/// The Secret the server writes in a tenant namespace.
pub(crate) const PACKAGE_SOURCES_SECRET_NAME: &str = "cloacina-package-sources";
/// The Secret an operator can write in a tenant namespace. When it exists,
/// the fetch step reads it in place of [`PACKAGE_SOURCES_SECRET_NAME`].
pub(crate) const OPERATOR_PACKAGE_SOURCES_SECRET_NAME: &str = "cloacina-package-sources-operator";
// The keys of the Secret. See the module documentation.
/// The key of the Git credentials.
pub const KEY_GIT_CREDENTIALS: &str = "git-credentials";
pub(crate) const KEY_KNOWN_HOSTS: &str = "known_hosts";
pub(crate) const KEY_CARGO_CONFIG: &str = "cargo-config.toml";
/// The key of the credentials of the Cargo registries.
pub const KEY_CARGO_CREDENTIALS: &str = "cargo-credentials.toml";
/// The key of the URL of the Python index.
pub const KEY_PYTHON_INDEX_URL: &str = "python-index-url";
/// The prefix of the key of the private key of a `git_ssh` source; the host
/// follows.
pub(crate) const KEY_SSH_KEY_PREFIX: &str = "ssh-key-";
/// The user name of a `git_https` source that gives none.
pub(crate) const DEFAULT_GIT_USERNAME: &str = "x-access-token";

/// The longest name of a source.
const MAX_NAME_LEN: usize = 63;
/// The longest token, password or user name.
const MAX_VALUE_LEN: usize = 4096;
/// The longest private key or `known_hosts` text.
const MAX_FILE_LEN: usize = 65536;

/// The error of a request or of a stored row. The message names the source
/// and the field, never a credential.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SourceError {
    /// The request is not valid (400).
    #[error("{0}")]
    Invalid(String),
    /// Another source has the same host or kind (409).
    #[error("{0}")]
    Conflict(String),
    /// A credential needs the secrets key, and the server has none (503).
    #[error(
        "the package source '{0}' has a credential, and the server has no secrets key (CLOACINA_SECRET_KEK)"
    )]
    NoKey(String),
    /// A stored row does not read (500).
    #[error("{0}")]
    Stored(String),
}

/// The fields of a source that are not credentials, stored as JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSettings {
    /// The host that the source serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The URL of the registry or of the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The user name for the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The `known_hosts` text of an SSH host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<String>,
}

/// The credentials of a source, stored encrypted as JSON.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCredential {
    /// The access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The password of the user name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// The SSH private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
}

impl SourceCredential {
    fn is_empty(&self) -> bool {
        self.token.is_none() && self.password.is_none() && self.private_key.is_none()
    }
}

impl std::fmt::Debug for SourceCredential {
    /// Names the credentials the source has, never a value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceCredential")
            .field("token", &self.token.is_some())
            .field("password", &self.password.is_some())
            .field("private_key", &self.private_key.is_some())
            .finish()
    }
}

/// One source, with its credentials in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSource {
    /// The name of the source.
    pub name: String,
    /// The kind of the source.
    pub kind: PackageSourceKind,
    /// The fields that are not credentials.
    pub settings: SourceSettings,
    /// The credentials.
    pub credential: SourceCredential,
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// Check the name of a source: 1 to 63 ASCII letters, digits, `-` and `_`,
/// the first a letter or a digit. The name of a `cargo_registry` source is
/// the registry name that `Cargo.toml` uses.
pub(crate) fn check_name(name: &str) -> Result<(), SourceError> {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !first_ok || !rest_ok || name.len() > MAX_NAME_LEN {
        return Err(SourceError::Invalid(format!(
            "the name '{name}' is not valid: use 1 to {MAX_NAME_LEN} ASCII letters, digits, '-' \
             and '_', and start with a letter or a digit"
        )));
    }
    Ok(())
}

/// Whether `raw` is a DNS host name.
fn is_host_name(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 253
        && raw.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Check the host of a source. `with_port`: a `:port` may follow.
fn check_host(name: &str, raw: &str, with_port: bool) -> Result<String, SourceError> {
    let (host, port) = match raw.rsplit_once(':') {
        Some((host, port)) if with_port => (host, Some(port)),
        _ => (raw, None),
    };
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0));
    if !is_host_name(host) || !port_ok {
        let form = if with_port {
            "a host name, with an optional ':port'"
        } else {
            "a host name, with no port"
        };
        return Err(SourceError::Invalid(format!(
            "package source '{name}': host '{raw}' is not valid: give {form}"
        )));
    }
    Ok(raw.to_ascii_lowercase())
}

/// Check a URL: one of `schemes`, a host, and no user name or password.
fn check_url(name: &str, raw: &str, schemes: &[&str]) -> Result<String, SourceError> {
    let invalid = |why: &str| SourceError::Invalid(format!("package source '{name}': url {why}"));
    // The message does not echo a URL that may hold a password.
    let url = url::Url::parse(raw).map_err(|_| invalid("is not a URL"))?;
    if !schemes.contains(&url.scheme()) {
        return Err(invalid(&format!(
            "must start with one of: {}",
            schemes
                .iter()
                .map(|s| format!("{s}://"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("has no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "must not hold a user name or a password: give them in their own fields",
        ));
    }
    Ok(raw.to_string())
}

/// Check a token, a password or a user name: not empty, one line, no control
/// characters. The message names the field, never the value.
fn check_value(name: &str, field: &str, raw: &str) -> Result<String, SourceError> {
    if raw.is_empty() || raw.len() > MAX_VALUE_LEN || raw.chars().any(char::is_control) {
        return Err(SourceError::Invalid(format!(
            "package source '{name}': {field} must be 1 to {MAX_VALUE_LEN} bytes on one line, \
             with no control characters"
        )));
    }
    Ok(raw.to_string())
}

/// Check the text of a file (a private key, `known_hosts`): not empty, no NUL.
/// Ends it with a new line.
fn check_file(name: &str, field: &str, raw: &str) -> Result<String, SourceError> {
    if raw.trim().is_empty() || raw.len() > MAX_FILE_LEN || raw.contains('\0') {
        return Err(SourceError::Invalid(format!(
            "package source '{name}': {field} must be 1 to {MAX_FILE_LEN} bytes of text"
        )));
    }
    let mut text = raw.replace("\r\n", "\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

/// Check a request and make the source it sets. Refuse a field that the kind
/// does not use, and a missing field that the kind needs.
///
/// # Errors
///
/// Returns [`SourceError::Invalid`] when the name or a field is not valid.
pub fn source_from_request(
    name: &str,
    request: SetPackageSourceRequest,
) -> Result<PackageSource, SourceError> {
    check_name(name)?;
    let kind = request.kind;
    let given: [(&str, bool); 7] = [
        ("host", request.host.is_some()),
        ("url", request.url.is_some()),
        ("username", request.username.is_some()),
        ("token", request.token.is_some()),
        ("password", request.password.is_some()),
        ("private_key", request.private_key.is_some()),
        ("known_hosts", request.known_hosts.is_some()),
    ];
    let (needed, optional): (&[&str], &[&str]) = match kind {
        PackageSourceKind::GitHttps => (&["host", "token"], &["username"]),
        PackageSourceKind::GitSsh => (&["host", "private_key", "known_hosts"], &[]),
        PackageSourceKind::CargoRegistry => (&["url"], &["token"]),
        PackageSourceKind::PythonIndex => (&["url"], &["username", "password"]),
    };
    for (field, present) in given {
        let used = needed.contains(&field) || optional.contains(&field);
        if present && !used {
            return Err(SourceError::Invalid(format!(
                "package source '{name}': a {} source takes no {field}",
                kind.as_str()
            )));
        }
        if !present && needed.contains(&field) {
            return Err(SourceError::Invalid(format!(
                "package source '{name}': a {} source needs {field}",
                kind.as_str()
            )));
        }
    }
    if kind == PackageSourceKind::PythonIndex
        && request.password.is_some()
        && request.username.is_none()
    {
        return Err(SourceError::Invalid(format!(
            "package source '{name}': a password needs a username"
        )));
    }

    let opt = |field: &str, v: &Option<String>| -> Result<Option<String>, SourceError> {
        v.as_deref()
            .map(|v| check_value(name, field, v))
            .transpose()
    };
    let settings = SourceSettings {
        host: request
            .host
            .as_deref()
            .map(|h| check_host(name, h, kind == PackageSourceKind::GitHttps))
            .transpose()?,
        url: request
            .url
            .as_deref()
            .map(|u| match kind {
                PackageSourceKind::CargoRegistry => check_url(
                    name,
                    u,
                    &["sparse+https", "sparse+http", "https", "http", "ssh"],
                ),
                _ => check_url(name, u, &["https", "http"]),
            })
            .transpose()?,
        username: opt("username", &request.username)?,
        known_hosts: request
            .known_hosts
            .as_deref()
            .map(|k| check_file(name, "known_hosts", k))
            .transpose()?,
    };
    let credential = SourceCredential {
        token: opt("token", &request.token)?,
        password: opt("password", &request.password)?,
        private_key: request
            .private_key
            .as_deref()
            .map(|k| check_file(name, "private_key", k))
            .transpose()?,
    };
    Ok(PackageSource {
        name: name.to_string(),
        kind,
        settings,
        credential,
    })
}

/// Refuse a source that clashes with another source of the tenant: two git
/// sources of one kind for one host, or two Python indexes. `others` are the
/// tenant's sources of other names.
///
/// # Errors
///
/// Returns [`SourceError::Conflict`] when there is a clash.
pub fn check_clash(
    source: &PackageSource,
    others: &[(String, PackageSourceKind, SourceSettings)],
) -> Result<(), SourceError> {
    for (other, kind, settings) in others {
        if *other == source.name || *kind != source.kind {
            continue;
        }
        let clash = match source.kind {
            PackageSourceKind::GitHttps | PackageSourceKind::GitSsh => {
                settings.host == source.settings.host
            }
            PackageSourceKind::PythonIndex => true,
            PackageSourceKind::CargoRegistry => false,
        };
        if clash {
            let what = match source.kind {
                PackageSourceKind::PythonIndex => "the Python index".to_string(),
                _ => format!(
                    "a {} source for host '{}'",
                    source.kind.as_str(),
                    source.settings.host.as_deref().unwrap_or_default()
                ),
            };
            return Err(SourceError::Conflict(format!(
                "the source '{other}' is {what}: change or remove it first"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// The associated data of the encrypted credential of a source:
/// `cloacina:package-source:v1:<tenant>:<name>`. A row copied to another
/// tenant or name does not decrypt. Frozen: a change makes every stored
/// credential unreadable.
pub(crate) fn credential_associated_data(tenant_id: &str, name: &str) -> Vec<u8> {
    format!("cloacina:package-source:v1:{tenant_id}:{name}").into_bytes()
}

/// The row values of a source: the kind, the settings as JSON, and the
/// credentials encrypted with `kek` (`None` when the source has none). A
/// credential with no `kek` is [`SourceError::NoKey`].
///
/// # Errors
///
/// Returns [`SourceError::NoKey`] for a credential with no `kek`, and
/// [`SourceError::Stored`] when the encryption fails.
pub fn seal(
    tenant_id: &str,
    source: &PackageSource,
    kek: Option<&[u8]>,
) -> Result<(String, String, Option<Vec<u8>>), SourceError> {
    let settings = serde_json::to_string(&source.settings)
        .map_err(|e| SourceError::Stored(format!("settings of '{}': {e}", source.name)))?;
    let sealed = if source.credential.is_empty() {
        None
    } else {
        let kek = kek.ok_or_else(|| SourceError::NoKey(source.name.clone()))?;
        let plain = serde_json::to_vec(&source.credential)
            .map_err(|_| SourceError::Stored(format!("credential of '{}'", source.name)))?;
        let sealed = cloacina::crypto::encrypt_bytes_bound(
            &plain,
            kek,
            &credential_associated_data(tenant_id, &source.name),
        )
        .map_err(|_| {
            SourceError::Stored(format!(
                "the credential of '{}' could not be encrypted",
                source.name
            ))
        })?;
        Some(sealed)
    };
    Ok((source.kind.as_str().to_string(), settings, sealed))
}

/// The kind and settings of a stored row.
///
/// # Errors
///
/// Returns [`SourceError::Stored`] when the row does not read.
pub fn row_settings(
    row: &cloacina_service_dal::TenantPackageSourceRow,
) -> Result<(PackageSourceKind, SourceSettings), SourceError> {
    let kind = PackageSourceKind::parse(&row.kind).ok_or_else(|| {
        SourceError::Stored(format!(
            "package source '{}' has an unknown kind '{}'",
            row.name, row.kind
        ))
    })?;
    let settings = serde_json::from_str(&row.settings).map_err(|e| {
        SourceError::Stored(format!(
            "the settings of package source '{}' do not read: {e}",
            row.name
        ))
    })?;
    Ok((kind, settings))
}

/// The answer form of a stored row. It never holds a credential.
///
/// # Errors
///
/// Returns [`SourceError::Stored`] when the row does not read.
pub fn info(
    row: &cloacina_service_dal::TenantPackageSourceRow,
) -> Result<PackageSourceInfo, SourceError> {
    let (kind, settings) = row_settings(row)?;
    Ok(PackageSourceInfo {
        name: row.name.clone(),
        kind,
        host: settings.host,
        url: settings.url,
        username: settings.username,
        has_credential: row.encrypted_credential.is_some(),
        created_at: row.created_at.to_rfc3339(),
        updated_at: row.updated_at.to_rfc3339(),
    })
}

/// A stored row with its credentials decrypted with `kek`.
///
/// # Errors
///
/// Returns [`SourceError::NoKey`] for a credential with no `kek`, and
/// [`SourceError::Stored`] when the row does not read or decrypt.
pub fn open(
    row: &cloacina_service_dal::TenantPackageSourceRow,
    kek: Option<&[u8]>,
) -> Result<PackageSource, SourceError> {
    let (kind, settings) = row_settings(row)?;
    let credential = match &row.encrypted_credential {
        None => SourceCredential::default(),
        Some(sealed) => {
            let kek = kek.ok_or_else(|| SourceError::NoKey(row.name.clone()))?;
            let plain = cloacina::crypto::decrypt_bytes_bound(
                sealed,
                kek,
                &credential_associated_data(&row.tenant_id, &row.name),
            )
            .map_err(|_| {
                SourceError::Stored(format!(
                    "the credential of package source '{}' does not decrypt: another secrets \
                     key, or a row moved from another tenant or name",
                    row.name
                ))
            })?;
            serde_json::from_slice(&plain).map_err(|_| {
                SourceError::Stored(format!(
                    "the credential of package source '{}' does not read",
                    row.name
                ))
            })?
        }
    };
    Ok(PackageSource {
        name: row.name.clone(),
        kind,
        settings,
        credential,
    })
}

/// The server secrets key, or `None` when the server has none. An invalid
/// key gives `None` too. The caller then refuses a credential.
pub fn server_kek() -> Option<Vec<u8>> {
    cloacina::security::SecretStoreResolver::kek_from_env().ok()
}

// ---------------------------------------------------------------------------
// The Secret
// ---------------------------------------------------------------------------

/// A string as a TOML basic string. JSON escapes are TOML escapes.
fn toml_string(raw: &str) -> String {
    serde_json::Value::String(raw.to_string()).to_string()
}

/// `https://<host>` with a user name and a password in it, percent-encoded,
/// with no trailing `/`.
fn url_with_login(base: &str, username: Option<&str>, password: Option<&str>) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    if let Some(user) = username {
        url.set_username(user).ok()?;
    }
    if let Some(password) = password {
        url.set_password(Some(password)).ok()?;
    }
    let mut text = url.to_string();
    if !base.ends_with('/') && text.ends_with('/') {
        text.pop();
    }
    Some(text)
}

/// The data of the Secret `PACKAGE_SOURCES_SECRET_NAME` of `tenant_id`
/// (see the module documentation for each key). `server_python_index` is the
/// Python index URL of the server. `public` gets it when `public` sets no
/// index of its own. No other tenant gets it (REQ-001).
pub fn secret_data(
    tenant_id: &str,
    sources: &[PackageSource],
    server_python_index: Option<&str>,
) -> BTreeMap<String, String> {
    let mut git_credentials = String::new();
    let mut known_hosts = String::new();
    let mut cargo_config = String::new();
    let mut cargo_credentials = String::new();
    let mut python_index = String::new();
    let mut ssh_keys = BTreeMap::new();
    let mut any_git = false;

    for source in sources {
        let s = &source.settings;
        let c = &source.credential;
        match source.kind {
            PackageSourceKind::GitHttps => {
                any_git = true;
                let (Some(host), Some(token)) = (&s.host, &c.token) else {
                    continue;
                };
                let user = s.username.as_deref().unwrap_or(DEFAULT_GIT_USERNAME);
                if let Some(line) =
                    url_with_login(&format!("https://{host}"), Some(user), Some(token))
                {
                    git_credentials.push_str(&line);
                    git_credentials.push('\n');
                }
            }
            PackageSourceKind::GitSsh => {
                any_git = true;
                let (Some(host), Some(key)) = (&s.host, &c.private_key) else {
                    continue;
                };
                ssh_keys.insert(format!("{KEY_SSH_KEY_PREFIX}{host}"), key.clone());
                if let Some(lines) = &s.known_hosts {
                    known_hosts.push_str(lines);
                }
            }
            PackageSourceKind::CargoRegistry => {
                let Some(index) = &s.url else { continue };
                cargo_config.push_str(&format!(
                    "[registries.{}]\nindex = {}\n\n",
                    source.name,
                    toml_string(index)
                ));
                if let Some(token) = &c.token {
                    cargo_credentials.push_str(&format!(
                        "[registries.{}]\ntoken = {}\n\n",
                        source.name,
                        toml_string(token)
                    ));
                }
            }
            PackageSourceKind::PythonIndex => {
                let Some(url) = &s.url else { continue };
                python_index = url_with_login(url, s.username.as_deref(), c.password.as_deref())
                    .unwrap_or_default();
            }
        }
    }
    if any_git {
        // Cargo then fetches git dependencies with the git program, which
        // reads the git credentials and the SSH settings.
        cargo_config.push_str("[net]\ngit-fetch-with-cli = true\n");
    }
    if python_index.is_empty() && tenant_id == PUBLIC_TENANT {
        python_index = server_python_index.unwrap_or_default().to_string();
    }

    let mut data = BTreeMap::from([
        (KEY_GIT_CREDENTIALS.to_string(), git_credentials),
        (KEY_KNOWN_HOSTS.to_string(), known_hosts),
        (KEY_CARGO_CONFIG.to_string(), cargo_config),
        (KEY_CARGO_CREDENTIALS.to_string(), cargo_credentials),
        (KEY_PYTHON_INDEX_URL.to_string(), python_index),
    ]);
    data.extend(ssh_keys);
    data
}

/// The Secret [`PACKAGE_SOURCES_SECRET_NAME`] with `data`, in base64 under
/// `data`, not `stringData`. The server-side apply then owns each key. A key
/// that a later apply leaves out (a removed SSH source) goes.
pub(crate) fn secret_manifest(
    namespace: &str,
    data: &BTreeMap<String, String>,
) -> serde_json::Value {
    use base64::Engine as _;
    let encoded: serde_json::Map<String, serde_json::Value> = data
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                base64::engine::general_purpose::STANDARD.encode(v).into(),
            )
        })
        .collect();
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": PACKAGE_SOURCES_SECRET_NAME,
            "namespace": namespace,
            "labels": { "cloacina.managed": "true" },
        },
        "type": "Opaque",
        "data": encoded,
    })
}

/// The merge patch that takes every key out of the Secret when the tenant
/// goes: the server has no right to delete Secrets.
pub(crate) fn empty_secret_patch() -> serde_json::Value {
    serde_json::json!({ "data": null })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(kind: PackageSourceKind) -> SetPackageSourceRequest {
        SetPackageSourceRequest {
            kind,
            host: None,
            url: None,
            username: None,
            token: None,
            password: None,
            private_key: None,
            known_hosts: None,
        }
    }

    const TOKEN: &str = "tok/en+value@1";
    const PASSWORD: &str = "pa:ss word";
    const KEY: &str =
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----";
    const KNOWN: &str = "git.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample";

    fn git_https() -> PackageSource {
        source_from_request(
            "corp-git",
            SetPackageSourceRequest {
                host: Some("Git.Example.com".into()),
                token: Some(TOKEN.into()),
                ..request(PackageSourceKind::GitHttps)
            },
        )
        .unwrap()
    }

    fn git_ssh() -> PackageSource {
        source_from_request(
            "corp-ssh",
            SetPackageSourceRequest {
                host: Some("git.example.com".into()),
                private_key: Some(KEY.into()),
                known_hosts: Some(KNOWN.into()),
                ..request(PackageSourceKind::GitSsh)
            },
        )
        .unwrap()
    }

    fn registry(token: Option<&str>) -> PackageSource {
        source_from_request(
            "corp-reg",
            SetPackageSourceRequest {
                url: Some("sparse+https://cargo.example.com/index/".into()),
                token: token.map(Into::into),
                ..request(PackageSourceKind::CargoRegistry)
            },
        )
        .unwrap()
    }

    fn python(login: bool) -> PackageSource {
        source_from_request(
            "corp-py",
            SetPackageSourceRequest {
                url: Some("https://pypi.example.com/simple/".into()),
                username: login.then(|| "robin".into()),
                password: login.then(|| PASSWORD.into()),
                ..request(PackageSourceKind::PythonIndex)
            },
        )
        .unwrap()
    }

    #[test]
    fn each_kind_takes_its_fields_only() {
        // A field the kind does not use.
        let err = source_from_request(
            "a",
            SetPackageSourceRequest {
                url: Some("https://git.example.com".into()),
                host: Some("git.example.com".into()),
                token: Some(TOKEN.into()),
                ..request(PackageSourceKind::GitHttps)
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            SourceError::Invalid("package source 'a': a git_https source takes no url".into())
        );
        // A field the kind needs.
        for (kind, missing) in [
            (PackageSourceKind::GitHttps, "host"),
            (PackageSourceKind::GitSsh, "host"),
            (PackageSourceKind::CargoRegistry, "url"),
            (PackageSourceKind::PythonIndex, "url"),
        ] {
            let err = source_from_request("a", request(kind)).unwrap_err();
            assert!(
                err.to_string().contains(&format!("needs {missing}")),
                "{err}"
            );
        }
        // A git HTTPS source needs a token; the others can be a URL alone.
        let err = source_from_request(
            "a",
            SetPackageSourceRequest {
                host: Some("git.example.com".into()),
                ..request(PackageSourceKind::GitHttps)
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("needs token"), "{err}");
        assert!(registry(None).credential.is_empty());
        assert!(python(false).credential.is_empty());
        // A password needs a user name.
        let err = source_from_request(
            "a",
            SetPackageSourceRequest {
                url: Some("https://pypi.example.com/simple".into()),
                password: Some(PASSWORD.into()),
                ..request(PackageSourceKind::PythonIndex)
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("needs a username"), "{err}");
    }

    #[test]
    fn names_hosts_and_urls_are_checked() {
        for bad in ["", "-a", "a b", "a/b", "a.b", &"a".repeat(64)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        for good in ["a", "corp-reg", "Corp_Reg9"] {
            check_name(good).unwrap();
        }
        assert_eq!(
            check_host("a", "git.example.com:8443", true).unwrap(),
            "git.example.com:8443"
        );
        for bad in [
            "git.example.com:8443",
            "https://git.example.com",
            "a..b",
            "",
        ] {
            assert!(check_host("a", bad, false).is_err(), "{bad}");
        }
        assert!(check_host("a", "git.example.com:0", true).is_err());

        let https = ["https", "http"];
        check_url("a", "https://pypi.example.com/simple", &https).unwrap();
        for bad in [
            "ftp://pypi.example.com",
            "pypi.example.com/simple",
            "https://",
        ] {
            assert!(check_url("a", bad, &https).is_err(), "{bad}");
        }
        // The check refuses a password in the URL, and does not echo it.
        let err = check_url("a", "https://robin:hunter2@pypi.example.com", &https).unwrap_err();
        assert!(!err.to_string().contains("hunter2"), "{err}");
    }

    #[test]
    fn a_bad_credential_is_refused_without_its_value() {
        let err = source_from_request(
            "a",
            SetPackageSourceRequest {
                host: Some("git.example.com".into()),
                token: Some("line1\nline2-secret".into()),
                ..request(PackageSourceKind::GitHttps)
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("token"), "{err}");
        assert!(!err.to_string().contains("secret"), "{err}");
    }

    #[test]
    fn two_sources_of_one_host_or_two_python_indexes_clash() {
        let others = |s: &PackageSource| vec![(s.name.clone(), s.kind, s.settings.clone())];
        let mut second = git_https();
        second.name = "other".into();
        assert!(matches!(
            check_clash(&second, &others(&git_https())),
            Err(SourceError::Conflict(_))
        ));
        // The same name replaces; a git SSH source of that host is fine.
        check_clash(&git_https(), &others(&git_https())).unwrap();
        check_clash(&git_ssh(), &others(&git_https())).unwrap();
        let mut py = python(false);
        py.name = "other".into();
        assert!(check_clash(&py, &others(&python(true))).is_err());
        let mut reg = registry(None);
        reg.name = "other".into();
        check_clash(&reg, &others(&registry(None))).unwrap();
    }

    #[test]
    fn a_credential_is_sealed_to_its_tenant_and_name() {
        let kek = [7u8; 32];
        let source = git_https();
        let (kind, settings, sealed) = seal("acme", &source, Some(&kek)).unwrap();
        let sealed = sealed.unwrap();
        assert_eq!(kind, "git_https");
        assert!(!settings.contains(TOKEN));
        let text = String::from_utf8_lossy(&sealed);
        assert!(!text.contains(TOKEN));

        let row = |tenant: &str, name: &str| cloacina_service_dal::TenantPackageSourceRow {
            tenant_id: tenant.into(),
            name: name.into(),
            kind: kind.clone(),
            settings: settings.clone(),
            encrypted_credential: Some(sealed.clone()),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        assert_eq!(open(&row("acme", "corp-git"), Some(&kek)).unwrap(), source);
        // Another tenant, another name or another key: no credential.
        assert!(open(&row("other", "corp-git"), Some(&kek)).is_err());
        assert!(open(&row("acme", "renamed"), Some(&kek)).is_err());
        assert!(open(&row("acme", "corp-git"), Some(&[8u8; 32])).is_err());
        assert_eq!(
            open(&row("acme", "corp-git"), None).unwrap_err(),
            SourceError::NoKey("corp-git".into())
        );
        // The answer form says a credential exists, and holds none.
        let answer = serde_json::to_string(&info(&row("acme", "corp-git")).unwrap()).unwrap();
        assert!(answer.contains("\"has_credential\":true"), "{answer}");
        assert!(!answer.contains(TOKEN), "{answer}");
        // The seal refuses a credential with no key; a URL alone needs none.
        assert_eq!(
            seal("acme", &source, None).unwrap_err(),
            SourceError::NoKey("corp-git".into())
        );
        assert_eq!(seal("acme", &registry(None), None).unwrap().2, None);
    }

    #[test]
    fn the_debug_form_holds_no_credential() {
        for source in [git_https(), git_ssh(), registry(Some(TOKEN)), python(true)] {
            let text = format!("{source:?}");
            for value in [TOKEN, PASSWORD, "AAAA\n"] {
                assert!(!text.contains(value), "{text}");
            }
        }
    }

    #[test]
    fn the_secret_holds_each_file_in_its_shape() {
        let data = secret_data(
            "acme",
            &[git_https(), git_ssh(), registry(Some(TOKEN)), python(true)],
            Some("https://mirror.example.com/simple"),
        );
        assert_eq!(
            data[KEY_GIT_CREDENTIALS],
            "https://x-access-token:tok%2Fen+value%401@git.example.com\n"
        );
        assert_eq!(data["ssh-key-git.example.com"], format!("{KEY}\n"));
        assert_eq!(data[KEY_KNOWN_HOSTS], format!("{KNOWN}\n"));
        assert_eq!(
            data[KEY_CARGO_CONFIG],
            "[registries.corp-reg]\nindex = \"sparse+https://cargo.example.com/index/\"\n\n\
             [net]\ngit-fetch-with-cli = true\n"
        );
        assert_eq!(
            data[KEY_CARGO_CREDENTIALS],
            format!("[registries.corp-reg]\ntoken = \"{TOKEN}\"\n\n")
        );
        assert_eq!(
            data[KEY_PYTHON_INDEX_URL],
            "https://robin:pa%3Ass%20word@pypi.example.com/simple/"
        );
        assert_eq!(data.len(), 6);
    }

    #[test]
    fn a_tenant_with_no_sources_gets_empty_keys_and_never_the_server_index() {
        let data = secret_data("acme", &[], Some("https://mirror.example.com/simple"));
        assert_eq!(data.len(), 5);
        assert!(data.values().all(String::is_empty), "{data:?}");
        // A registry with no token: its index, and no credentials.
        let data = secret_data("acme", &[registry(None)], None);
        assert!(data[KEY_CARGO_CONFIG].contains("[registries.corp-reg]"));
        assert!(!data[KEY_CARGO_CONFIG].contains("[net]"));
        assert_eq!(data[KEY_CARGO_CREDENTIALS], "");
    }

    #[test]
    fn the_server_index_serves_public_only_and_its_own_index_wins() {
        let server = Some("https://mirror.example.com/simple");
        assert_eq!(
            secret_data(PUBLIC_TENANT, &[], server)[KEY_PYTHON_INDEX_URL],
            "https://mirror.example.com/simple"
        );
        assert_eq!(
            secret_data(PUBLIC_TENANT, &[python(false)], server)[KEY_PYTHON_INDEX_URL],
            "https://pypi.example.com/simple/"
        );
        assert_eq!(secret_data("acme", &[], server)[KEY_PYTHON_INDEX_URL], "");
    }

    #[test]
    fn the_manifest_carries_the_data_in_base64_and_the_patch_empties_it() {
        use base64::Engine as _;
        let data = secret_data("acme", &[git_https()], None);
        let manifest = secret_manifest("cloacina-tenant-acme", &data);
        assert_eq!(manifest["metadata"]["name"], PACKAGE_SOURCES_SECRET_NAME);
        assert_eq!(manifest["metadata"]["namespace"], "cloacina-tenant-acme");
        assert!(manifest.get("stringData").is_none());
        let encoded = manifest["data"][KEY_GIT_CREDENTIALS].as_str().unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            data[KEY_GIT_CREDENTIALS]
        );
        assert_eq!(empty_secret_patch(), serde_json::json!({ "data": null }));
    }
}
