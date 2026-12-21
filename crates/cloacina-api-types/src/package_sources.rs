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

//! The package sources of a tenant (CLOACINA-T-1483): the private git hosts,
//! cargo registries and Python index that the tenant's builds fetch from.
//!
//! A credential (a token, a password, a private key) is write-only. Only the
//! request body of `PUT` carries it. No answer carries it: an answer says
//! only whether the source has a credential.

use serde::{Deserialize, Serialize};

/// The kind of a package source.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PackageSourceKind {
    /// Git over HTTPS: a token for one host.
    GitHttps,
    /// Git over SSH: a private key and the known hosts of one host.
    GitSsh,
    /// A cargo registry: the name of the source is the registry name, with
    /// an index URL and an optional token.
    CargoRegistry,
    /// A Python package index: a URL with an optional user name and
    /// password. A tenant has one at most.
    PythonIndex,
}

impl PackageSourceKind {
    /// The wire name of the kind.
    pub fn as_str(&self) -> &'static str {
        match self {
            PackageSourceKind::GitHttps => "git_https",
            PackageSourceKind::GitSsh => "git_ssh",
            PackageSourceKind::CargoRegistry => "cargo_registry",
            PackageSourceKind::PythonIndex => "python_index",
        }
    }

    /// The kind of a wire name.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "git_https" => Some(PackageSourceKind::GitHttps),
            "git_ssh" => Some(PackageSourceKind::GitSsh),
            "cargo_registry" => Some(PackageSourceKind::CargoRegistry),
            "python_index" => Some(PackageSourceKind::PythonIndex),
            _ => None,
        }
    }
}

/// Request body for `PUT /v1/tenants/{tenant_id}/package-sources/{name}`:
/// set one source, or replace it. Each kind uses some of the fields:
///
/// - `git_https`: `host` and `token`; `username` is optional
///   (default `x-access-token`).
/// - `git_ssh`: `host`, `private_key` and `known_hosts`.
/// - `cargo_registry`: `url` (the index URL); `token` is optional.
/// - `python_index`: `url`; `username` and `password` are optional.
///
/// The server refuses a field that the kind does not use. The `Debug` output hides
/// each credential.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SetPackageSourceRequest {
    /// The kind of the source. It sets which other fields the request must
    /// give.
    pub kind: PackageSourceKind,
    /// The host name, with a port for `git_https` only
    /// (`git.example.com`, `git.example.com:8443`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The index URL of a cargo registry (`sparse+https://...`,
    /// `https://...` or `ssh://...`) or of a Python index (`https://...`).
    /// It must not hold a user name or a password: give them in their own
    /// fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The user name of a `git_https` or `python_index` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The token of a `git_https` or `cargo_registry` source. Write-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The password of a `python_index` source. Write-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// The private key of a `git_ssh` source, in OpenSSH or PEM form.
    /// Write-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    /// The `known_hosts` lines of the host of a `git_ssh` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<String>,
}

impl std::fmt::Debug for SetPackageSourceRequest {
    /// Hides the token, the password and the private key (NFR-001).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hidden = |v: &Option<String>| v.as_ref().map(|_| "<hidden>");
        f.debug_struct("SetPackageSourceRequest")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("url", &self.url)
            .field("username", &self.username)
            .field("token", &hidden(&self.token))
            .field("password", &hidden(&self.password))
            .field("private_key", &hidden(&self.private_key))
            .field("known_hosts", &self.known_hosts)
            .finish()
    }
}

/// One package source of a tenant, as an answer gives it. It never holds a
/// credential: `has_credential` says whether the source has one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PackageSourceInfo {
    /// The name of the source. For a `cargo_registry`, the registry name.
    pub name: String,
    /// The kind of the source.
    pub kind: PackageSourceKind,
    /// The host name of a `git_https` or `git_ssh` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The index URL of a `cargo_registry` or `python_index` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The user name of a `git_https` or `python_index` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Whether the source has a token, a password or a private key.
    pub has_credential: bool,
    /// RFC 3339 timestamp.
    pub created_at: String,
    /// RFC 3339 timestamp.
    pub updated_at: String,
}

/// `DELETE /v1/tenants/{tenant_id}/package-sources/{name}` response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PackageSourceDeletedResponse {
    /// Always `"deleted"`.
    pub status: String,
    /// The name of the source.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_debug_form_hides_each_credential() {
        let request = SetPackageSourceRequest {
            kind: PackageSourceKind::PythonIndex,
            host: None,
            url: Some("https://pypi.example.com/simple".into()),
            username: Some("robin".into()),
            token: Some("tok-value".into()),
            password: Some("pass-value".into()),
            private_key: Some("key-value".into()),
            known_hosts: None,
        };
        let text = format!("{request:?}");
        for value in ["tok-value", "pass-value", "key-value"] {
            assert!(!text.contains(value), "{text}");
        }
        assert!(text.contains("robin"), "{text}");
    }

    #[test]
    fn a_kind_has_one_wire_name() {
        for kind in [
            PackageSourceKind::GitHttps,
            PackageSourceKind::GitSsh,
            PackageSourceKind::CargoRegistry,
            PackageSourceKind::PythonIndex,
        ] {
            let json = serde_json::to_value(kind).unwrap();
            assert_eq!(json, kind.as_str());
            assert_eq!(PackageSourceKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(PackageSourceKind::parse("svn"), None);
    }
}
