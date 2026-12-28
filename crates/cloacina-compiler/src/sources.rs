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

//! The package sources of a tenant in the fetch step of a build
//! (CLOACINA-T-1484, COLLIERY-I-0707).
//!
//! On Kubernetes a build Job runs two containers. The fetch container runs
//! first. It mounts the tenant's package sources Secret and writes the git,
//! SSH and cargo settings into a private folder. Then it downloads the crates
//! and the Python wheels.
//!
//! The build container runs the package's code after
//! it: the cargo build, its `build.rs` and proc macros, the describe step. It
//! mounts no Secret and not the private folder. Thus the credentials are not
//! in its environment and not on its file system.
//!
//! The fetch container leaves a [`Handoff`] for the build container. It
//! holds the index URLs of the cargo registries and the Python index URL,
//! without a login. The build then fetches nothing from the network.
//!
//! The Secret has one file per key (see `crates/cloacina-server-fleet/src/package_sources.rs`):
//! `git-credentials`, `known_hosts`, `cargo-config.toml`,
//! `cargo-credentials.toml`, `python-index-url`, and one `ssh-key-<host>` per
//! SSH host. A key that is missing or empty means none. No file names a
//! path: this module writes the git and SSH settings.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const KEY_GIT_CREDENTIALS: &str = "git-credentials";
const KEY_KNOWN_HOSTS: &str = "known_hosts";
const KEY_CARGO_CONFIG: &str = "cargo-config.toml";
const KEY_CARGO_CREDENTIALS: &str = "cargo-credentials.toml";
const KEY_PYTHON_INDEX_URL: &str = "python-index-url";
const KEY_SSH_KEY_PREFIX: &str = "ssh-key-";

/// The file of the [`Handoff`] in the fetch folder.
const HANDOFF_FILE: &str = "fetched.json";
/// The cargo home of a fetch with credentials, in the fetch folder.
const PRIVATE_CARGO_HOME: &str = "cargo-home";

/// One cargo registry of the sources.
#[derive(Clone, PartialEq, Eq)]
struct CargoRegistry {
    index: String,
    token: Option<String>,
}

/// The package sources of one Secret, read from the folder that holds it.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct PackageSources {
    /// The name of the folder of the Secret, which is the Secret's name.
    /// `None`: no folder holds a file.
    secret: Option<String>,
    git_credentials: String,
    known_hosts: String,
    registries: BTreeMap<String, CargoRegistry>,
    git_fetch_with_cli: bool,
    python_index_url: Option<String>,
    /// The private key of each SSH host.
    ssh_keys: BTreeMap<String, String>,
}

impl std::fmt::Debug for PackageSources {
    /// Names the sources, never a credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageSources")
            .field("secret", &self.secret)
            .field("git_https", &!self.git_credentials.trim().is_empty())
            .field("registries", &self.registries.keys().collect::<Vec<_>>())
            .field("python_index", &self.python_index_url.is_some())
            .field("ssh_hosts", &self.ssh_keys.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// A folder holds a Secret when it holds a file whose name does not start
/// with a dot. Kubernetes mounts an optional Secret that does not exist as an
/// empty folder, and keeps its own data in hidden entries.
fn holds_files(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|e| !e.file_name().to_string_lossy().starts_with('.'))
        })
        .unwrap_or(false)
}

fn read_key(dir: &Path, key: &str) -> Result<String, String> {
    match std::fs::read_to_string(dir.join(key)) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("the key `{key}` does not read: {e}")),
    }
}

/// A registry name cargo takes in an environment variable name.
fn valid_registry_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

impl PackageSources {
    /// The sources of the first folder of `dirs` that holds a Secret. The
    /// fetch container gets the operator's folder first: when the operator's
    /// Secret exists, the fetch reads it in place of the server's, whole. No folder
    /// with files: no sources.
    pub(crate) fn read_first(dirs: &[PathBuf]) -> Result<Self, String> {
        match dirs.iter().find(|d| holds_files(d)) {
            Some(dir) => Self::read(dir),
            None => Ok(Self::default()),
        }
    }

    fn read(dir: &Path) -> Result<Self, String> {
        let secret = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        let named = |e: String| format!("the package sources Secret `{secret}`: {e}");
        let mut sources = Self {
            secret: Some(secret.clone()),
            git_credentials: read_key(dir, KEY_GIT_CREDENTIALS).map_err(named)?,
            known_hosts: read_key(dir, KEY_KNOWN_HOSTS).map_err(named)?,
            ..Self::default()
        };

        let config = read_key(dir, KEY_CARGO_CONFIG).map_err(named)?;
        let config: toml::Table = config
            .parse()
            .map_err(|_| named(format!("`{KEY_CARGO_CONFIG}` is not TOML")))?;
        for (key, value) in &config {
            match key.as_str() {
                "registries" => {
                    let Some(table) = value.as_table() else {
                        return Err(named(format!(
                            "`{KEY_CARGO_CONFIG}`: `registries` is not a table"
                        )));
                    };
                    for (name, registry) in table {
                        if !valid_registry_name(name) {
                            return Err(named(format!(
                                "`{KEY_CARGO_CONFIG}`: the registry name `{name}` is not \
                                 letters, digits, `-` and `_`"
                            )));
                        }
                        let index = registry
                            .get("index")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|i| !i.is_empty())
                            .ok_or_else(|| {
                                named(format!(
                                    "`{KEY_CARGO_CONFIG}`: the registry `{name}` has no index"
                                ))
                            })?;
                        if without_login(index) != index {
                            return Err(named(format!(
                                "`{KEY_CARGO_CONFIG}`: the index URL of the registry `{name}` \
                                 holds a login; put the token in `{KEY_CARGO_CREDENTIALS}`"
                            )));
                        }
                        sources.registries.insert(
                            name.clone(),
                            CargoRegistry {
                                index: index.to_string(),
                                token: None,
                            },
                        );
                    }
                }
                "net" => {
                    sources.git_fetch_with_cli = value
                        .get("git-fetch-with-cli")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                }
                other => {
                    tracing::warn!(
                        secret = %secret,
                        key = other,
                        "package sources: cargo-config.toml key not used by the fetch step"
                    );
                }
            }
        }

        let credentials = read_key(dir, KEY_CARGO_CREDENTIALS).map_err(named)?;
        let credentials: toml::Table = credentials
            .parse()
            .map_err(|_| named(format!("`{KEY_CARGO_CREDENTIALS}` is not TOML")))?;
        if let Some(table) = credentials.get("registries").and_then(|v| v.as_table()) {
            for (name, entry) in table {
                let Some(token) = entry.get("token").and_then(|v| v.as_str()) else {
                    continue;
                };
                let registry = sources.registries.get_mut(name).ok_or_else(|| {
                    named(format!(
                        "`{KEY_CARGO_CREDENTIALS}`: the registry `{name}` has a token and no \
                         index in `{KEY_CARGO_CONFIG}`"
                    ))
                })?;
                if !token.is_empty() {
                    registry.token = Some(token.to_string());
                }
            }
        }

        let index = read_key(dir, KEY_PYTHON_INDEX_URL).map_err(named)?;
        let index = index.trim();
        if !index.is_empty() {
            sources.python_index_url = Some(index.to_string());
        }

        let entries =
            std::fs::read_dir(dir).map_err(|e| named(format!("the folder does not read: {e}")))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(host) = name.strip_prefix(KEY_SSH_KEY_PREFIX) else {
                continue;
            };
            if !valid_host(host) {
                return Err(named(format!("`{name}`: `{host}` is not a host name")));
            }
            let key = read_key(dir, &name).map_err(named)?;
            if !key.trim().is_empty() {
                sources.ssh_keys.insert(host.to_string(), key);
            }
        }
        Ok(sources)
    }

    /// Where the sources come from, for a log line or an error.
    pub(crate) fn origin(&self) -> String {
        match &self.secret {
            Some(secret) => format!("the package sources of the Secret `{secret}`"),
            None => "no package sources".to_string(),
        }
    }

    /// True when the sources hold a credential: a git token, an SSH key, a
    /// registry token or a login in the Python index URL. A fetch with a
    /// credential does not read the cargo settings of the package or of the
    /// shared cargo home. Build code wrote them, and cargo can run a program
    /// that they name.
    pub(crate) fn has_credentials(&self) -> bool {
        !self.git_credentials.trim().is_empty()
            || !self.ssh_keys.is_empty()
            || self.registries.values().any(|r| r.token.is_some())
            || self
                .python_index_url
                .as_deref()
                .is_some_and(|u| without_login(u) != u)
    }

    /// The Python index URL, with its login.
    pub(crate) fn python_index_url(&self) -> Option<&str> {
        self.python_index_url.as_deref()
    }

    /// Write the files of git, SSH and cargo into `private` and give the
    /// environment of the fetch children. `private` is a folder that only the
    /// fetch container mounts.
    ///
    /// - git reads `gitconfig` (`GIT_CONFIG_GLOBAL`): the credential store
    ///   file and the SSH command with its own `ssh_config`.
    /// - SSH uses the key of each host (mode 0400), `IdentitiesOnly`, and the
    ///   known hosts of the sources only (`StrictHostKeyChecking yes`).
    /// - cargo gets each registry, its token and the `cargo:token` credential
    ///   provider in the environment. The environment wins over a cargo
    ///   configuration file, so no file can send a token elsewhere or run a
    ///   credential program.
    pub(crate) fn write_files(&self, private: &Path) -> Result<Vec<(String, String)>, String> {
        std::fs::create_dir_all(private)
            .map_err(|e| format!("the private folder of the fetch step: {e}"))?;
        let path = |name: &str| private.join(name).to_string_lossy().into_owned();
        let mut gitconfig = String::new();
        if !self.git_credentials.trim().is_empty() {
            write_private(
                &private.join(KEY_GIT_CREDENTIALS),
                &self.git_credentials,
                0o600,
            )?;
            gitconfig.push_str(&format!(
                "[credential]\n\thelper = store --file={}\n",
                path(KEY_GIT_CREDENTIALS)
            ));
        }
        if !self.ssh_keys.is_empty() {
            let mut ssh_config = String::new();
            for (host, key) in &self.ssh_keys {
                let file = format!("{KEY_SSH_KEY_PREFIX}{host}");
                let mut key = key.clone();
                if !key.ends_with('\n') {
                    key.push('\n');
                }
                write_private(&private.join(&file), &key, 0o400)?;
                ssh_config.push_str(&format!(
                    "Host {host}\n  IdentityFile {}\n  IdentitiesOnly yes\n\n",
                    path(&file)
                ));
            }
            ssh_config.push_str(&format!(
                "Host *\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n  \
                 StrictHostKeyChecking yes\n  BatchMode yes\n",
                path(KEY_KNOWN_HOSTS)
            ));
            write_private(&private.join(KEY_KNOWN_HOSTS), &self.known_hosts, 0o600)?;
            write_private(&private.join("ssh_config"), &ssh_config, 0o600)?;
            gitconfig.push_str(&format!(
                "[core]\n\tsshCommand = ssh -F {}\n",
                path("ssh_config")
            ));
        }
        write_private(&private.join("gitconfig"), &gitconfig, 0o600)?;

        let mut env = vec![
            ("GIT_CONFIG_GLOBAL".to_string(), path("gitconfig")),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
            (
                "CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS".to_string(),
                "cargo:token".to_string(),
            ),
        ];
        if self.git_fetch_with_cli
            || !self.git_credentials.trim().is_empty()
            || !self.ssh_keys.is_empty()
        {
            env.push((
                "CARGO_NET_GIT_FETCH_WITH_CLI".to_string(),
                "true".to_string(),
            ));
        }
        for (name, registry) in &self.registries {
            env.push((registry_var(name, "INDEX"), registry.index.clone()));
            env.push((
                registry_var(name, "CREDENTIAL_PROVIDER"),
                "cargo:token".to_string(),
            ));
            if let Some(token) = &registry.token {
                env.push((registry_var(name, "TOKEN"), token.clone()));
            }
        }
        Ok(env)
    }

    /// What the build container needs from the fetch: no credential.
    /// `cargo_home`: the private cargo home of a fetch with credentials.
    pub(crate) fn handoff(&self, cargo_home: Option<PathBuf>) -> Handoff {
        Handoff {
            registries: self
                .registries
                .iter()
                .map(|(name, r)| (name.clone(), r.index.clone()))
                .collect(),
            python_index_url: self.python_index_url.as_deref().map(without_login),
            cargo_home,
            ..Handoff::default()
        }
    }

    /// `text` with each credential of the sources replaced by `***`: an
    /// error of git, cargo or uv can quote a URL.
    pub(crate) fn redact(&self, text: &str) -> String {
        let mut secrets: Vec<String> = Vec::new();
        for line in self.git_credentials.lines() {
            if let Some(password) = url_password(line.trim()) {
                secrets.push(password);
            }
        }
        if let Some(url) = &self.python_index_url
            && let Some(password) = url_password(url)
        {
            secrets.push(password);
        }
        for registry in self.registries.values() {
            if let Some(token) = &registry.token {
                secrets.push(token.clone());
            }
        }
        for key in self.ssh_keys.values() {
            secrets.extend(key.lines().map(str::to_string));
        }
        // Each value in its stored form and decoded, longest first.
        let mut forms: Vec<String> = secrets
            .iter()
            .flat_map(|s| [s.clone(), percent_decode(s)])
            .filter(|s| s.trim().len() >= 4)
            .collect();
        forms.sort_by_key(|s| std::cmp::Reverse(s.len()));
        forms.dedup();
        let mut out = text.to_string();
        for secret in forms {
            out = out.replace(&secret, "***");
        }
        out
    }
}

/// The CA file of the fetch children, in the private folder
/// (CLOACINA-T-1497).
const CA_BUNDLE_FILE: &str = "ca-bundle.pem";

/// The CA store of an image, by distribution: the first of these files that
/// exists.
const SYSTEM_CA_FILES: &[&str] = &[
    // Debian, Ubuntu (the compiler image), Alpine.
    "/etc/ssl/certs/ca-certificates.crt",
    // Fedora, RHEL.
    "/etc/pki/tls/certs/ca-bundle.crt",
    // openSUSE.
    "/etc/ssl/ca-bundle.pem",
    // macOS.
    "/etc/ssl/cert.pem",
];

/// The CA store that git, cargo and uv trust by default: the file that
/// `SSL_CERT_FILE` names, else the first of [`SYSTEM_CA_FILES`] that exists.
pub(crate) fn system_ca_file() -> Option<PathBuf> {
    std::env::var_os("SSL_CERT_FILE")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            SYSTEM_CA_FILES
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
        })
}

/// CLOACINA-T-1497: git, cargo and uv of the fetch trust the server's extra
/// CA file (`--extra-ca-bundle`, `extraCaBundle`) and the image's CA store.
/// Each of the three takes one file in place of its store. Thus the file
/// holds both: the store `system` first, then `extra_pem`. With no store,
/// the file holds the extra CAs only.
///
/// The function writes the file into `private`. It gives the environment of
/// the fetch children: `GIT_SSL_CAINFO` (git), `CARGO_HTTP_CAINFO` (cargo)
/// and `SSL_CERT_FILE` (uv).
pub(crate) fn write_ca_bundle(
    private: &Path,
    system: Option<&Path>,
    extra_pem: &str,
) -> Result<Vec<(String, String)>, String> {
    let mut bundle = match system {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read the CA store {}: {e}", path.display()))?,
        None => {
            tracing::warn!(
                "the fetch step found no CA store in the image: git, cargo and uv trust the \
                 extra CA bundle only"
            );
            String::new()
        }
    };
    if !bundle.is_empty() && !bundle.ends_with('\n') {
        bundle.push('\n');
    }
    bundle.push_str(extra_pem);
    let file = private.join(CA_BUNDLE_FILE);
    write_private(&file, &bundle, 0o600)?;
    let file = file.to_string_lossy().into_owned();
    Ok(["GIT_SSL_CAINFO", "CARGO_HTTP_CAINFO", "SSL_CERT_FILE"]
        .into_iter()
        .map(|name| (name.to_string(), file.clone()))
        .collect())
}

/// The cargo environment variable of a field of a registry:
/// `CARGO_REGISTRIES_<NAME>_<FIELD>`, the name in upper case and `-` as `_`.
fn registry_var(name: &str, field: &str) -> String {
    format!(
        "CARGO_REGISTRIES_{}_{field}",
        name.to_ascii_uppercase().replace('-', "_")
    )
}

/// Write a file that only this user reads, with `mode`. A file that is there
/// goes first, so this also replaces a read-only file.
fn write_private(path: &Path, contents: &str, mode: u32) -> Result<(), String> {
    use std::io::Write as _;
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    file.write_all(contents.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The user information of a URL (`user:password`), when it has one.
fn userinfo(url: &str) -> Option<&str> {
    let rest = &url[url.find("://")? + 3..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    authority.rfind('@').map(|at| &authority[..at])
}

/// `url` with no user name and no password.
pub(crate) fn without_login(url: &str) -> String {
    match userinfo(url) {
        Some(info) => {
            let start = url.find("://").map(|i| i + 3).unwrap_or(0);
            format!("{}{}", &url[..start], &url[start + info.len() + 1..])
        }
        None => url.to_string(),
    }
}

/// The password of a URL with a login, as the URL holds it.
fn url_password(url: &str) -> Option<String> {
    let info = userinfo(url)?;
    let (_, password) = info.split_once(':')?;
    (!password.is_empty()).then(|| password.to_string())
}

/// `%XX` escapes decoded. A broken escape stays as it is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What the fetch container leaves for the build container: no credential.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Handoff {
    /// The index URL of each cargo registry, by name.
    pub registries: BTreeMap<String, String>,
    /// The Python index URL, without its login. `uv` keys its cache by the
    /// index URL without the login, so the build finds the wheels the fetch
    /// downloaded.
    pub python_index_url: Option<String>,
    /// The cargo home the fetch filled, when the fetch had credentials. `None`:
    /// the cargo home of the settings.
    pub cargo_home: Option<PathBuf>,
    /// The fetch of a maintenance build (CLOACINA-T-1496): each package whose
    /// fetch failed, with the reason. The reason names the sources and no
    /// credential. The interface pass does not rebuild such a package. It
    /// counts the failed fetch and sets the next try. After the last try, it
    /// marks the package as needing a new publish (CLOACINA-T-1499).
    pub fetch_failed: BTreeMap<uuid::Uuid, String>,
    /// The fetch of a maintenance build could not read or set up the
    /// package sources, so it fetched for no package (CLOACINA-T-1499). The
    /// interface pass puts off each package it would rebuild, and marks
    /// none.
    pub sources_failed: Option<String>,
}

impl Handoff {
    /// Write the hand-off into `fetch_dir`.
    pub(crate) fn write(&self, fetch_dir: &Path) -> Result<(), String> {
        let value = serde_json::json!({
            "registries": self.registries,
            "python_index_url": self.python_index_url,
            "cargo_home": self.cargo_home.as_ref().map(|p| p.to_string_lossy()),
            "fetch_failed": self
                .fetch_failed
                .iter()
                .map(|(id, reason)| (id.to_string(), reason))
                .collect::<BTreeMap<_, _>>(),
            "sources_failed": self.sources_failed,
        });
        std::fs::create_dir_all(fetch_dir)
            .and_then(|()| std::fs::write(fetch_dir.join(HANDOFF_FILE), value.to_string()))
            .map_err(|e| format!("cannot write the hand-off of the fetch step: {e}"))
    }

    /// Read the hand-off the fetch container wrote into `fetch_dir`.
    pub fn read(fetch_dir: &Path) -> Result<Self, String> {
        let path = fetch_dir.join(HANDOFF_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("the fetch step left no hand-off at {}: {e}", path.display()))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("the hand-off at {} is not JSON: {e}", path.display()))?;
        let registries = value["registries"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let fetch_failed = value["fetch_failed"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(id, reason)| {
                        Some((id.parse().ok()?, reason.as_str()?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            registries,
            python_index_url: value["python_index_url"].as_str().map(str::to_string),
            cargo_home: value["cargo_home"].as_str().map(PathBuf::from),
            fetch_failed,
            sources_failed: value["sources_failed"].as_str().map(str::to_string),
        })
    }

    /// The environment of the build children: the index of each registry,
    /// and the cargo home the fetch filled.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = self
            .registries
            .iter()
            .map(|(name, index)| (registry_var(name, "INDEX"), index.clone()))
            .collect();
        if let Some(home) = &self.cargo_home {
            env.push((
                "CARGO_HOME".to_string(),
                home.to_string_lossy().into_owned(),
            ));
        }
        env
    }
}

/// The private cargo home of a fetch with credentials, in `fetch_dir`.
pub(crate) fn private_cargo_home(fetch_dir: &Path) -> PathBuf {
    fetch_dir.join(PRIVATE_CARGO_HOME)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "reg-token-0001";
    const GIT_TOKEN: &str = "git+token/0002";
    const PASSWORD: &str = "py-pass-0003";
    const KEY: &str =
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAAkeybody0004\n-----END OPENSSH PRIVATE KEY-----\n";

    /// A folder in the shape of the Secret the server writes, as Kubernetes
    /// mounts it (with a hidden data folder).
    fn secret_dir(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("..data")).unwrap();
        let files = [
            (
                KEY_GIT_CREDENTIALS,
                "https://x-access-token:git%2Btoken%2F0002@git.example.com\n".to_string(),
            ),
            (
                KEY_KNOWN_HOSTS,
                "ssh.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample\n".to_string(),
            ),
            (
                KEY_CARGO_CONFIG,
                "[registries.corp-reg]\nindex = \"sparse+https://cargo.example.com/index/\"\n\n\
                 [registries.open]\nindex = \"sparse+https://open.example.com/\"\n\n\
                 [net]\ngit-fetch-with-cli = true\n"
                    .to_string(),
            ),
            (
                KEY_CARGO_CREDENTIALS,
                format!("[registries.corp-reg]\ntoken = \"{TOKEN}\"\n"),
            ),
            (
                KEY_PYTHON_INDEX_URL,
                format!("https://robin:{PASSWORD}@pypi.example.com/simple"),
            ),
            ("ssh-key-ssh.example.com", KEY.to_string()),
        ];
        for (key, value) in files {
            std::fs::write(dir.join(key), value).unwrap();
        }
        dir
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// CLOACINA-T-1497: the CA file of the fetch holds the image's store and
    /// then the extra CAs, and git, cargo and uv each get it.
    #[test]
    fn the_ca_bundle_adds_the_extra_cas_to_the_image_store() {
        let tmp = tempfile::tempdir().unwrap();
        let private = tmp.path().join("private");
        std::fs::create_dir_all(&private).unwrap();
        let store = tmp.path().join("ca-certificates.crt");
        std::fs::write(&store, "IMAGE ROOTS").unwrap();

        let env = write_ca_bundle(&private, Some(&store), "EXTRA CA\n").unwrap();
        let file = private.join("ca-bundle.pem");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "IMAGE ROOTS\nEXTRA CA\n"
        );
        assert_eq!(mode(&file), 0o600);
        let file = file.to_string_lossy().into_owned();
        let env: BTreeMap<String, String> = env.into_iter().collect();
        let names: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            ["CARGO_HTTP_CAINFO", "GIT_SSL_CAINFO", "SSL_CERT_FILE"]
        );
        assert!(env.values().all(|v| *v == file), "{env:?}");

        // No store in the image: the extra CAs only.
        write_ca_bundle(&private, None, "EXTRA CA\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(private.join("ca-bundle.pem")).unwrap(),
            "EXTRA CA\n"
        );
        // A store that does not read is an error that names it.
        let err = write_ca_bundle(&private, Some(&tmp.path().join("none.crt")), "X").unwrap_err();
        assert!(err.contains("none.crt"), "{err}");
    }

    #[test]
    fn the_operator_secret_wins_and_an_empty_folder_is_no_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let operator = tmp.path().join("cloacina-package-sources-operator");
        std::fs::create_dir_all(operator.join("..data")).unwrap();
        let server = secret_dir(tmp.path(), "cloacina-package-sources");

        // The operator's folder is empty: its Secret does not exist.
        let read = PackageSources::read_first(&[operator.clone(), server.clone()]).unwrap();
        assert_eq!(read.secret.as_deref(), Some("cloacina-package-sources"));
        assert!(read.has_credentials());

        // The operator's Secret exists: it is used whole, even with no
        // credential in it.
        std::fs::write(
            operator.join(KEY_PYTHON_INDEX_URL),
            "https://mirror.example.com/simple",
        )
        .unwrap();
        let read = PackageSources::read_first(&[operator, server]).unwrap();
        assert_eq!(
            read.secret.as_deref(),
            Some("cloacina-package-sources-operator")
        );
        assert!(read.registries.is_empty());
        assert!(!read.has_credentials());
        assert_eq!(
            read.python_index_url(),
            Some("https://mirror.example.com/simple")
        );

        // No folder: no sources.
        let none = PackageSources::read_first(&[tmp.path().join("absent")]).unwrap();
        assert_eq!(none, PackageSources::default());
        assert_eq!(none.origin(), "no package sources");
    }

    #[test]
    fn the_fetch_files_and_environment_hold_each_source() {
        let tmp = tempfile::tempdir().unwrap();
        let sources = PackageSources::read_first(&[secret_dir(tmp.path(), "s")]).unwrap();
        let private = tmp.path().join("private");
        let env: BTreeMap<String, String> =
            sources.write_files(&private).unwrap().into_iter().collect();
        let p = |name: &str| private.join(name).to_string_lossy().into_owned();

        assert_eq!(env["GIT_CONFIG_GLOBAL"], p("gitconfig"));
        assert_eq!(env["GIT_CONFIG_NOSYSTEM"], "1");
        assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");
        assert_eq!(env["CARGO_NET_GIT_FETCH_WITH_CLI"], "true");
        assert_eq!(
            env["CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS"],
            "cargo:token"
        );
        assert_eq!(
            env["CARGO_REGISTRIES_CORP_REG_INDEX"],
            "sparse+https://cargo.example.com/index/"
        );
        assert_eq!(env["CARGO_REGISTRIES_CORP_REG_TOKEN"], TOKEN);
        assert_eq!(
            env["CARGO_REGISTRIES_CORP_REG_CREDENTIAL_PROVIDER"],
            "cargo:token"
        );
        assert_eq!(
            env["CARGO_REGISTRIES_OPEN_INDEX"],
            "sparse+https://open.example.com/"
        );
        // A registry with no token gets none.
        assert!(!env.contains_key("CARGO_REGISTRIES_OPEN_TOKEN"));

        let gitconfig = std::fs::read_to_string(private.join("gitconfig")).unwrap();
        assert_eq!(
            gitconfig,
            format!(
                "[credential]\n\thelper = store --file={}\n[core]\n\tsshCommand = ssh -F {}\n",
                p("git-credentials"),
                p("ssh_config")
            )
        );
        let ssh_config = std::fs::read_to_string(private.join("ssh_config")).unwrap();
        assert_eq!(
            ssh_config,
            format!(
                "Host ssh.example.com\n  IdentityFile {}\n  IdentitiesOnly yes\n\n\
                 Host *\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n  \
                 StrictHostKeyChecking yes\n  BatchMode yes\n",
                p("ssh-key-ssh.example.com"),
                p("known_hosts")
            )
        );
        assert_eq!(
            std::fs::read_to_string(private.join("ssh-key-ssh.example.com")).unwrap(),
            KEY
        );
        // ssh refuses a key that others can read.
        assert_eq!(mode(&private.join("ssh-key-ssh.example.com")), 0o400);
        assert_eq!(mode(&private.join("git-credentials")), 0o600);

        // A second write replaces the read-only key.
        sources.write_files(&private).unwrap();
    }

    #[test]
    fn a_tenant_with_no_sources_gets_no_credential_files() {
        let tmp = tempfile::tempdir().unwrap();
        let private = tmp.path().join("private");
        let env: BTreeMap<String, String> = PackageSources::default()
            .write_files(&private)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            std::fs::read_to_string(private.join("gitconfig")).unwrap(),
            ""
        );
        assert!(!private.join("git-credentials").exists());
        assert!(!private.join("ssh_config").exists());
        assert!(!env.contains_key("CARGO_NET_GIT_FETCH_WITH_CLI"));
        assert!(!env.keys().any(|k| k.starts_with("CARGO_REGISTRIES_")));
    }

    #[test]
    fn the_handoff_holds_no_credential_and_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let sources = PackageSources::read_first(&[secret_dir(tmp.path(), "s")]).unwrap();
        let fetch_dir = tmp.path().join("fetch");
        let mut handoff = sources.handoff(Some(private_cargo_home(&fetch_dir)));
        // CLOACINA-T-1496: a maintenance fetch lists each package whose
        // fetch failed, with a reason that names no credential.
        let failed = uuid::Uuid::new_v4();
        handoff.fetch_failed.insert(
            failed,
            sources.redact(&format!("cargo fetch failed: token {TOKEN}")),
        );
        // CLOACINA-T-1499: and why it could not read the sources.
        handoff.sources_failed = Some("the sources do not read".to_string());
        handoff.write(&fetch_dir).unwrap();

        let text = std::fs::read_to_string(fetch_dir.join(HANDOFF_FILE)).unwrap();
        for secret in [TOKEN, GIT_TOKEN, PASSWORD, "keybody"] {
            assert!(!text.contains(secret), "{text}");
        }
        let read = Handoff::read(&fetch_dir).unwrap();
        assert_eq!(read, handoff);
        assert_eq!(read.fetch_failed[&failed], "cargo fetch failed: token ***");
        assert_eq!(
            read.python_index_url.as_deref(),
            Some("https://pypi.example.com/simple")
        );
        let env: BTreeMap<String, String> = read.env().into_iter().collect();
        assert_eq!(
            env,
            BTreeMap::from([
                (
                    "CARGO_HOME".to_string(),
                    fetch_dir.join("cargo-home").to_string_lossy().into_owned()
                ),
                (
                    "CARGO_REGISTRIES_CORP_REG_INDEX".to_string(),
                    "sparse+https://cargo.example.com/index/".to_string()
                ),
                (
                    "CARGO_REGISTRIES_OPEN_INDEX".to_string(),
                    "sparse+https://open.example.com/".to_string()
                ),
            ])
        );
        assert!(Handoff::read(&tmp.path().join("absent")).is_err());
    }

    #[test]
    fn redact_takes_out_each_credential_in_each_form() {
        let tmp = tempfile::tempdir().unwrap();
        let sources = PackageSources::read_first(&[secret_dir(tmp.path(), "s")]).unwrap();
        let text = format!(
            "fatal: https://x-access-token:git%2Btoken%2F0002@git.example.com ({GIT_TOKEN}) \
             token {TOKEN} index https://robin:{PASSWORD}@pypi.example.com/simple AAAAkeybody0004"
        );
        let out = sources.redact(&text);
        for secret in [TOKEN, GIT_TOKEN, "git%2Btoken%2F0002", PASSWORD, "keybody"] {
            assert!(!out.contains(secret), "{out}");
        }
        assert!(out.contains("git.example.com"), "{out}");
        assert!(out.contains("pypi.example.com"), "{out}");
        // The debug form names the sources only.
        let debug = format!("{sources:?}");
        for secret in [TOKEN, GIT_TOKEN, PASSWORD, "keybody"] {
            assert!(!debug.contains(secret), "{debug}");
        }
    }

    #[test]
    fn a_source_that_cannot_be_used_names_itself_and_no_value() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cloacina-package-sources-operator");
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join(KEY_CARGO_CONFIG),
            "[registries.corp]\nindex = \"https://user:hunter2@cargo.example.com/\"\n",
        )
        .unwrap();
        let err = PackageSources::read_first(std::slice::from_ref(&dir)).unwrap_err();
        assert!(err.contains("cloacina-package-sources-operator"), "{err}");
        assert!(err.contains("`corp`") && !err.contains("hunter2"), "{err}");

        std::fs::write(dir.join(KEY_CARGO_CONFIG), "").unwrap();
        std::fs::write(
            dir.join(KEY_CARGO_CREDENTIALS),
            "[registries.ghost]\ntoken = \"hunter2\"\n",
        )
        .unwrap();
        let err = PackageSources::read_first(std::slice::from_ref(&dir)).unwrap_err();
        assert!(err.contains("`ghost`") && !err.contains("hunter2"), "{err}");

        std::fs::write(dir.join(KEY_CARGO_CREDENTIALS), "").unwrap();
        std::fs::write(dir.join("ssh-key-bad host"), "k").unwrap();
        let err = PackageSources::read_first(&[dir]).unwrap_err();
        assert!(err.contains("not a host name"), "{err}");
    }

    #[test]
    fn a_login_comes_off_a_url() {
        assert_eq!(
            without_login("https://u:p@pypi.example.com/simple"),
            "https://pypi.example.com/simple"
        );
        assert_eq!(
            without_login("https://pypi.example.com/simple/a@b"),
            "https://pypi.example.com/simple/a@b"
        );
        assert_eq!(
            url_password("https://u:p%40ss@h.example.com"),
            Some("p%40ss".to_string())
        );
        assert_eq!(percent_decode("p%40ss%2"), "p@ss%2");
    }
}
