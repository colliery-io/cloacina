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

//! Why a package has no build yet: `pending_reason` of the workflow detail
//! (CLOACINA-T-1604, CLOACINA-T-1623).

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::registry::workflow_registry::{InspectedPackage, WorkflowRegistryImpl};
use tracing::warn;

use crate::AppState;
use crate::actuator::build_waits::BuildWait;
use crate::actuator::builds::Cap;

/// How long a package waits before the detail gives a reason
/// (CLOACINA-T-1604). A compiler that runs claims the row at its next poll, and
/// a server that starts the builds looks each 30 seconds. So a package that
/// still waits after this time has a cause. A running build reports each 10
/// seconds.
const PENDING_GRACE_S: i64 = 60;

/// What a server that starts the builds itself knows of one build.
#[derive(Debug, Clone, Copy, Default)]
struct ServerBuild {
    /// Why the build pass did not start the build. `None` also on a replica
    /// that does not lead the fleet loop.
    wait: Option<BuildWait>,
    /// For a `building` row: the seconds since its build started or last
    /// reported.
    silent_s: Option<i64>,
}

/// The `pending_reason` of an inspected package of `tenant_id`.
pub(super) async fn pending_reason_of(
    state: &AppState,
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    tenant_id: &str,
    package: &InspectedPackage,
) -> Option<String> {
    let now = chrono::Utc::now();
    let waited_s = (now - package.metadata.created_at).num_seconds();
    let status = package.build_status.as_str();
    if package.superseded || waited_s < PENDING_GRACE_S {
        return None;
    }
    if state.build_policy.is_none() {
        return standing_compiler_reason(tenant_id, status, waited_s);
    }
    let id = package.metadata.id;
    let reported_at = if status == "building" {
        registry.build_reported_at(id).await.unwrap_or_else(|e| {
            warn!(package = %id, error = %e, "could not read the last report of the build");
            None
        })
    } else {
        None
    };
    let build = ServerBuild {
        wait: state.build_waits.of(tenant_id, id),
        silent_s: reported_at.map(|at| (now - at).num_seconds()),
    };
    server_build_reason(status, waited_s, build)
}

/// The reason on a server with standing compilers. The server keeps no list of
/// compilers: a compiler writes to the database only while it builds. So the
/// reason is what the row shows: the time that it waited, and that a compiler
/// builds the packages of one tenant. `None` for a package that is not
/// `pending`.
fn standing_compiler_reason(tenant_id: &str, build_status: &str, waited_s: i64) -> Option<String> {
    (build_status == "pending").then(|| {
        format!(
            "no compiler has built this package in {}. A compiler builds the packages of one \
             tenant: make sure that a compiler runs for tenant '{tenant_id}' \
             (`cloacinactl compiler start --tenant-schema {tenant_id}`).",
            duration(waited_s)
        )
    })
}

/// The reason on a server that starts the builds itself: the build did not
/// start, or it started and does not report. `None` for a build that runs and
/// reports, and for a package that is not `pending` or `building`.
///
/// The text goes to the users of a tenant. So it does not have the error of a
/// start that failed, which can name parts of the cluster. The log of the
/// server has it.
fn server_build_reason(build_status: &str, waited_s: i64, build: ServerBuild) -> Option<String> {
    if !matches!(build_status, "pending" | "building") {
        return None;
    }
    // The pass claims the row before each start, and a later tick puts it back.
    // So the row of a build that does not start is `pending` or `building`.
    if let Some(BuildWait::StartFailed { tries }) = build.wait {
        let times = if tries == 1 { "time" } else { "times" };
        return Some(format!(
            "the server tried {tries} {times} to start the build of this package, and the build \
             did not start. The server tries again. The operator finds the cause in the log of \
             the server (`builds: start failed`)."
        ));
    }
    if build_status == "building" {
        let silent_s = build.silent_s.filter(|s| *s >= PENDING_GRACE_S)?;
        return Some(format!(
            "the server started the build of this package, and the build has not reported for {}. \
             It can still wait for a machine or for its image, or fetch the dependencies of the \
             package.",
            duration(silent_s)
        ));
    }
    let waited = duration(waited_s);
    Some(match build.wait {
        Some(BuildWait::Cap {
            cap: Cap::Tenant,
            max,
        }) => format!(
            "the server has not started the build of this package in {waited}: {max} builds of \
             the tenant run, the most at one time. The build starts after one of them ends."
        ),
        Some(BuildWait::Cap {
            cap: Cap::Cluster,
            max,
        }) => format!(
            "the server has not started the build of this package in {waited}: the server has \
             {max} builds, the most at one time (`CLOACINA_TENANT_COMPILER_MAX_BUILDS`). The \
             build starts after one of them ends."
        ),
        _ => format!(
            "the server has not started the build of this package in {waited}. The server starts \
             the builds itself, and only a limited number run at one time. The operator finds \
             the cause in the log of the server (the lines with `builds:` or `build waits:`)."
        ),
    })
}

fn duration(seconds: i64) -> String {
    if seconds < 120 {
        format!("{seconds} seconds")
    } else {
        format!("{} minutes", seconds / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1604: a package that no compiler builds says so, and names
    /// the compiler of its tenant.
    #[test]
    fn a_package_that_waits_names_the_compiler_of_its_tenant() {
        let reason = standing_compiler_reason("acme", "pending", 75).expect("a reason");
        assert!(
            reason.contains("no compiler has built this package in 75 seconds"),
            "{reason}"
        );
        assert!(
            reason.contains("`cloacinactl compiler start --tenant-schema acme`"),
            "{reason}"
        );
        let reason = standing_compiler_reason("public", "pending", 600).expect("a reason");
        assert!(reason.contains("in 10 minutes"), "{reason}");
        assert!(reason.contains("--tenant-schema public"), "{reason}");
        for status in ["building", "success", "failed", "skipped"] {
            assert_eq!(
                standing_compiler_reason("acme", status, 600),
                None,
                "{status}"
            );
        }
    }

    /// CLOACINA-T-1623: a build that the server did not start says what it
    /// waits for.
    #[test]
    fn a_build_that_did_not_start_says_what_it_waits_for() {
        let reason = |wait| {
            server_build_reason(
                "pending",
                300,
                ServerBuild {
                    wait,
                    silent_s: None,
                },
            )
            .expect("a reason")
        };
        let cap = |cap, max| Some(BuildWait::Cap { cap, max });
        let tenant = reason(cap(Cap::Tenant, 4));
        assert!(tenant.contains("in 5 minutes: 4 builds of the tenant run"));
        let cluster = reason(cap(Cap::Cluster, 16));
        assert!(cluster.contains("in 5 minutes: the server has 16 builds"));
        // Another replica leads the fleet loop: this one does not know more.
        let unknown = reason(None);
        assert!(unknown.contains("has not started the build of this package in 5 minutes."));
        for text in [tenant, cluster, unknown] {
            assert!(!text.contains("compiler start"), "{text}");
        }
    }

    /// CLOACINA-T-1623: the row of a build that does not start is `building`
    /// after a try, then `pending` again.
    #[test]
    fn a_start_that_fails_gives_the_number_of_tries() {
        for status in ["pending", "building"] {
            let build = |tries| ServerBuild {
                wait: Some(BuildWait::StartFailed { tries }),
                silent_s: Some(3),
            };
            let reason = server_build_reason(status, 90, build(1)).expect("a reason");
            assert!(reason.contains("tried 1 time to start"), "{reason}");
            let reason = server_build_reason(status, 90, build(5)).expect("a reason");
            assert!(reason.contains("tried 5 times to start"), "{reason}");
            assert!(reason.contains("`builds: start failed`"), "{reason}");
        }
    }

    /// CLOACINA-T-1623: a build that started and does not report has a reason.
    /// A build that reports has none, however long it runs.
    #[test]
    fn a_build_that_started_and_does_not_report_says_so() {
        let reason = |silent_s| {
            server_build_reason(
                "building",
                3600,
                ServerBuild {
                    wait: None,
                    silent_s,
                },
            )
        };
        let text = reason(Some(240)).expect("a reason");
        assert!(text.contains("the server started the build"), "{text}");
        assert!(text.contains("has not reported for 4 minutes"), "{text}");
        assert_eq!(reason(Some(PENDING_GRACE_S - 1)), None);
        assert_eq!(reason(None), None);
        for status in ["success", "failed", "skipped"] {
            assert_eq!(
                server_build_reason(status, 3600, ServerBuild::default()),
                None,
                "{status}"
            );
        }
    }
}
