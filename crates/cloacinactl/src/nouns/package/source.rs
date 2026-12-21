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

//! The source of a package, from git, when `package pack` runs in a git
//! checkout (CLOACINA-T-1372). It holds the remote URL with no credentials,
//! `HEAD`, and the package folder from the repository root. It also says
//! whether the working tree has changes with no commit.

use std::path::Path;
use std::process::Command;

use cloacina_workflow_plugin::PackageSource;

/// Run `git -C <dir> <args>`. `None` when git is not there or the command
/// fails. Else its standard output, trimmed.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The source of the package in `dir`, or `None` when `dir` is not in a git
/// checkout.
pub(crate) fn read_git_source(dir: &Path) -> Option<PackageSource> {
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    let top = std::fs::canonicalize(&top).ok()?;
    let here = std::fs::canonicalize(dir).ok()?;
    let path = here.strip_prefix(&top).ok().map(|rel| {
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        if parts.is_empty() {
            ".".to_string()
        } else {
            parts.join("/")
        }
    });
    let commit = git(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).filter(|c| !c.is_empty());
    let repository = remote_url(dir).map(|url| strip_credentials(&url));
    let dirty = git(dir, &["status", "--porcelain"]).map(|out| !out.is_empty());
    Some(PackageSource {
        repository,
        commit,
        path,
        dirty,
    })
}

/// The URL of the remote `origin`, else of the first remote.
fn remote_url(dir: &Path) -> Option<String> {
    if let Some(url) = git(dir, &["remote", "get-url", "origin"]).filter(|u| !u.is_empty()) {
        return Some(url);
    }
    let remotes = git(dir, &["remote"])?;
    let first = remotes.lines().next()?.trim().to_string();
    git(dir, &["remote", "get-url", &first]).filter(|u| !u.is_empty())
}

/// The URL with no credentials. The function removes the `user:password@`
/// or `token@` part of a `scheme://` URL. It keeps a scp-like address
/// (`git@host:org/repo.git`), which names a user and no secret.
pub(crate) fn strip_credentials(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let rest_start = scheme_end + 3;
    let rest = &url[rest_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    match authority.rfind('@') {
        Some(at) => format!(
            "{}{}{}",
            &url[..rest_start],
            &authority[at + 1..],
            &rest[authority_end..]
        ),
        None => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_stripped_from_a_url() {
        assert_eq!(
            strip_credentials("https://robin:s3cret@git.example.com/team/jobs.git"),
            "https://git.example.com/team/jobs.git"
        );
        assert_eq!(
            strip_credentials("https://ghp_0123456789abcdef@github.com/acme/jobs.git"),
            "https://github.com/acme/jobs.git"
        );
        assert_eq!(
            strip_credentials("https://oauth2:tok@en@git.example.com:8443/a/b"),
            "https://git.example.com:8443/a/b"
        );
        assert_eq!(
            strip_credentials("ssh://git@git.example.com/team/jobs.git"),
            "ssh://git.example.com/team/jobs.git"
        );
        // Nothing to strip.
        assert_eq!(
            strip_credentials("https://github.com/acme/jobs.git"),
            "https://github.com/acme/jobs.git"
        );
        assert_eq!(
            strip_credentials("git@github.com:acme/jobs.git"),
            "git@github.com:acme/jobs.git"
        );
        // An `@` in the path is not a credential.
        assert_eq!(
            strip_credentials("https://git.example.com/a/b@c"),
            "https://git.example.com/a/b@c"
        );
    }

    #[test]
    fn outside_git_there_is_no_source() {
        let tmp = tempfile::tempdir().unwrap();
        // A temp dir is not in a checkout, unless the temp root itself is.
        if git(tmp.path(), &["rev-parse", "--show-toplevel"]).is_none() {
            assert!(read_git_source(tmp.path()).is_none());
        }
    }
}
