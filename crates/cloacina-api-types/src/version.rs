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

//! Release versions between a server, its agents and its clients.
//!
//! - An agent registers with its release. The server accepts an agent of its
//!   own minor (not a newer patch) and of the minor before. It refuses an
//!   older or a newer one ([`check_agent_release`]). It also refuses an agent
//!   from before the last full stop ([`FULL_STOP`]). An agent that sends no
//!   release is from before the field: it counts as
//!   [`RELEASE_OF_AN_AGENT_WITH_NO_VERSION`].
//! - The server tells its release in `/health` and in the header
//!   [`VERSION_HEADER`] on every answer. A client of another minor gets a
//!   warning ([`client_skew_warning`]), never a refusal.

use std::fmt;

/// The release of this build. The server, the agent, `cloacinactl` and the
/// SDKs have one version, and each release has all of them.
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// The header with the server's release, on every answer of the server.
pub const VERSION_HEADER: &str = "x-cloacina-version";

/// The release whose upgrade is a full stop (CLOACINA-T-1778): no part of an
/// earlier release works beside this release or a later one.
pub const FULL_STOP: Release = Release {
    major: 0,
    minor: 16,
    patch: 0,
};

/// The release an agent counts as when its register has no `agent_version`:
/// the field came after 0.12.
pub const RELEASE_OF_AN_AGENT_WITH_NO_VERSION: &str = "0.12.0";

/// The error code when the server refuses a register for the release of the
/// agent.
pub const AGENT_VERSION_UNSUPPORTED: &str = "agent_version_unsupported";

/// A release `major.minor.patch`. The parse ignores a pre-release or build
/// suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release {
    /// The major number.
    pub major: u64,
    /// The minor number.
    pub minor: u64,
    /// The patch number.
    pub patch: u64,
}

impl Release {
    /// Read a release from text such as `0.13.1` or `0.13.1-rc.1`. The parse
    /// ignores a pre-release or build suffix.
    ///
    ///
    /// # Errors
    ///
    /// Returns a message when the text is not three numbers that dots separate.
    pub fn parse(text: &str) -> Result<Self, String> {
        let core = text.trim().split(['-', '+']).next().unwrap_or_default();
        let parts: Vec<&str> = core.split('.').collect();
        let bad = || format!("'{text}' is not a release (major.minor.patch)");
        if parts.len() != 3 {
            return Err(bad());
        }
        let n = |p: &str| p.parse::<u64>().map_err(|_| bad());
        Ok(Self {
            major: n(parts[0])?,
            minor: n(parts[1])?,
            patch: n(parts[2])?,
        })
    }

    fn same_minor(&self, other: &Self) -> bool {
        self.major == other.major && self.minor == other.minor
    }

    /// `0.13`.
    pub fn minor_label(&self) -> String {
        format!("{}.{}", self.major, self.minor)
    }

    /// The minor before this one that works beside it, if there is one in the
    /// same major.
    fn previous_minor(&self) -> Option<Self> {
        self.minor
            .checked_sub(1)
            .map(|minor| Self {
                major: self.major,
                minor,
                patch: 0,
            })
            .filter(|previous| !crosses_full_stop(previous, self))
    }
}

impl fmt::Display for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Whether the upgrade from `older` to `newer` is a full stop
/// ([`FULL_STOP`]).
pub fn crosses_full_stop(older: &Release, newer: &Release) -> bool {
    *older < FULL_STOP && *newer >= FULL_STOP
}

/// Whether a server of release `server` accepts an agent of release `agent`
/// (`None`: the agent sent none). `Err` is the message of the refusal, with
/// both releases and the action to take.
///
/// # Errors
///
/// Returns the message of the refusal in these cases:
///
/// - `server` or the agent release is not a release.
/// - The agent is newer than the server.
/// - The agent is older than the minor before the server.
/// - The agent is from before a full stop ([`FULL_STOP`]), and the server is not.
pub fn check_agent_release(server: &str, agent: Option<&str>) -> Result<(), String> {
    let server = Release::parse(server)?;
    let sent_none = agent.is_none();
    let sent = agent.unwrap_or(RELEASE_OF_AN_AGENT_WITH_NO_VERSION);
    let Ok(agent) = Release::parse(sent) else {
        return Err(format!(
            "agent release '{sent}' cannot be read; this server is {server}: run an agent of {}",
            accepted(&server)
        ));
    };
    let unnamed = if sent_none {
        " (it sent no release; an agent from before 0.13 counts as 0.12)"
    } else {
        ""
    };
    if agent > server {
        return Err(format!(
            "agent {agent}{unnamed} is newer than server {server}: upgrade the server first"
        ));
    }
    let previous = server.previous_minor();
    if agent.same_minor(&server) || previous.is_some_and(|p| agent.same_minor(&p)) {
        return Ok(());
    }
    Err(format!(
        "agent {agent}{unnamed} is older than this server accepts ({}; server {server}): \
         upgrade the agent",
        accepted(&server)
    ))
}

/// `0.13 or 0.14`, the minors a server accepts.
fn accepted(server: &Release) -> String {
    match server.previous_minor() {
        Some(previous) => format!("{} or {}", previous.minor_label(), server.minor_label()),
        None => server.minor_label(),
    }
}

/// The warning a client of release `client` gives when the server is of
/// release `server` and of another minor. `None`: same minor, or a release
/// that the parse cannot read.
pub fn client_skew_warning(client: &str, server: &str) -> Option<String> {
    let (Ok(c), Ok(s)) = (Release::parse(client), Release::parse(server)) else {
        return None;
    };
    if c.same_minor(&s) {
        return None;
    }
    let step = if c > s {
        "this client is newer than the server; some calls may not exist there"
    } else {
        "upgrade this client"
    };
    Some(format!(
        "warning: this client is {c} and the server is {s} ({step})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_accepts_its_own_minor_and_the_one_before() {
        assert_eq!(check_agent_release("0.14.1", Some("0.14.1")), Ok(()));
        assert_eq!(check_agent_release("0.14.1", Some("0.14.0")), Ok(()));
        assert_eq!(check_agent_release("0.14.1", Some("0.13.7")), Ok(()));
    }

    #[test]
    fn an_older_agent_is_refused_with_both_releases() {
        let e = check_agent_release("0.14.1", Some("0.12.3")).unwrap_err();
        assert!(e.contains("0.12.3") && e.contains("0.14.1"), "{e}");
        assert!(e.contains("0.13 or 0.14"), "{e}");
        assert!(e.contains("upgrade the agent"), "{e}");
    }

    /// CLOACINA-T-1778: 0.16 accepts no agent of the minor before it. The
    /// next minor accepts one again.
    #[test]
    fn a_server_after_the_full_stop_refuses_the_minor_before_it() {
        for server in ["0.16.0", "0.16.3"] {
            let e = check_agent_release(server, Some("0.15.0")).unwrap_err();
            assert!(e.contains("0.15.0") && e.contains(server), "{e}");
            assert!(e.contains("accepts (0.16;"), "{e}");
            assert!(e.contains("upgrade the agent"), "{e}");
            assert_eq!(check_agent_release(server, Some("0.16.0")), Ok(()));
        }
        assert_eq!(check_agent_release("0.17.0", Some("0.16.2")), Ok(()));
        assert!(check_agent_release("0.17.0", Some("0.15.9")).is_err());
        assert_eq!(check_agent_release("0.15.1", Some("0.14.0")), Ok(()));
    }

    #[test]
    fn a_newer_agent_is_refused_minor_or_patch() {
        let e = check_agent_release("0.14.1", Some("0.15.0")).unwrap_err();
        assert!(e.contains("0.15.0") && e.contains("0.14.1"), "{e}");
        assert!(e.contains("upgrade the server first"), "{e}");
        assert!(check_agent_release("0.14.1", Some("0.14.2")).is_err());
    }

    #[test]
    fn an_agent_with_no_release_counts_as_0_12() {
        assert_eq!(check_agent_release("0.13.0", None), Ok(()));
        assert_eq!(check_agent_release("0.12.0", None), Ok(()));
        let e = check_agent_release("0.14.0", None).unwrap_err();
        assert!(e.contains("0.12.0") && e.contains("sent no release"), "{e}");
    }

    #[test]
    fn an_unreadable_agent_release_is_refused() {
        assert!(check_agent_release("0.14.0", Some("latest")).is_err());
    }

    #[test]
    fn a_client_of_another_minor_gets_a_warning() {
        assert_eq!(client_skew_warning("0.14.0", "0.14.3"), None);
        let newer = client_skew_warning("0.15.0", "0.14.3").unwrap();
        assert!(
            newer.contains("0.15.0") && newer.contains("0.14.3"),
            "{newer}"
        );
        assert!(newer.contains("newer"), "{newer}");
        let older = client_skew_warning("0.13.0", "0.14.3").unwrap();
        assert!(older.contains("upgrade this client"), "{older}");
        assert_eq!(client_skew_warning("0.14.0", "garbage"), None);
    }

    #[test]
    fn this_release_reads() {
        Release::parse(RELEASE).unwrap();
    }
}
