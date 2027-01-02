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

//! What an agent must have to run a package (CLOACINA-T-1795).
//!
//! Tasks, polls and reactors read [`PackageNeeds`] and give it to
//! [`select_fleet_agent`](crate::agent_registry::select_fleet_agent). Thus a new
//! rule about which agents can run a package has one home.

use cloacina::dal::DAL;
use cloacina::dal::unified::workflow_packages::DispatchPackage;
use cloacina::registry::error::RegistryError;
use cloacina_service_dal::FleetAgent;

/// What an agent must have to run a package, or to run some packages together.
/// The default has no needs: each agent is good.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageNeeds {
    /// The plugin interface versions of the builds (CLOACINA-T-1086). The agent
    /// must load each of them. A package with no recorded version adds none.
    pub interfaces: Vec<u32>,
    /// The targets that have a build of the package. `None`: each target is
    /// good.
    pub platforms: Option<Vec<String>>,
}

impl PackageNeeds {
    /// Reads the needs of `active`, the build of `package` in the schema of
    /// `dal`.
    ///
    /// CLOACINA-T-0780: an interpreted package runs on each target. A compiled
    /// package runs only where a library exists: the primary build and the
    /// builds for other targets. CLOACINA-T-1048: a Python package with
    /// vendored native wheels records the platforms of the wheels, and runs
    /// only on these. A pure Python package records none.
    ///
    /// # Errors
    ///
    /// Returns the error of the read of the builds. The targets are then
    /// unknown. They are not "only the primary build" (CLOACINA-T-1793).
    pub async fn read(
        dal: &DAL,
        package: &str,
        active: &DispatchPackage,
    ) -> Result<Self, RegistryError> {
        let platforms = if active.language.eq_ignore_ascii_case("python") {
            active.python_platforms.clone()
        } else {
            let mut targets = dal
                .workflow_packages()
                .get_artifact_triples_for_package(package, &active.version)
                .await?;
            // CLOACINA-T-1201: the primary is built for the target of its
            // compiler, not for the target of this server.
            targets.push(active.primary_build_target());
            Some(targets)
        };
        Ok(Self {
            interfaces: active.plugin_interface_version.into_iter().collect(),
            platforms,
        })
    }

    /// The needs of the two packages together: one agent runs the two.
    #[must_use]
    pub fn and(mut self, other: Self) -> Self {
        for interface in other.interfaces {
            if !self.interfaces.contains(&interface) {
                self.interfaces.push(interface);
            }
        }
        self.platforms = match (self.platforms, other.platforms) {
            (Some(mine), Some(theirs)) => {
                Some(mine.into_iter().filter(|t| theirs.contains(t)).collect())
            }
            (mine, theirs) => mine.or(theirs),
        };
        self
    }

    /// Whether the agent can run the package. This is not whether the agent has
    /// room now.
    pub fn met_by(&self, agent: &FleetAgent) -> bool {
        self.interface_met_by(agent) && self.platform_met_by(agent)
    }

    /// Whether the agent loads each plugin interface version. An agent that
    /// reports no version loads no package that records one.
    pub(crate) fn interface_met_by(&self, agent: &FleetAgent) -> bool {
        self.interfaces
            .iter()
            .all(|v| agent.plugin_interface_version == Some(*v))
    }

    /// Whether the target of the agent has a build.
    fn platform_met_by(&self, agent: &FleetAgent) -> bool {
        self.platforms
            .as_ref()
            .is_none_or(|ts| ts.iter().any(|t| t == &agent.target_triple))
    }
}

#[cfg(test)]
impl PackageNeeds {
    /// The needs of a build of this plugin interface version.
    pub(crate) fn interface(version: u32) -> Self {
        Self {
            interfaces: vec![version],
            platforms: None,
        }
    }

    /// The needs of a package with a build for each of `targets`.
    pub(crate) fn built_for(targets: &[&str]) -> Self {
        Self {
            interfaces: Vec::new(),
            platforms: Some(targets.iter().map(|t| t.to_string()).collect()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(target: &str, interface: Option<u32>) -> FleetAgent {
        let mut agent = crate::agent_registry::test_fleet_agent("a", 1, Some("acme"));
        agent.target_triple = target.to_string();
        agent.plugin_interface_version = interface;
        agent
    }

    #[test]
    fn one_agent_must_meet_the_needs_of_each_package() {
        let both = PackageNeeds::interface(8)
            .and(PackageNeeds::built_for(&["arm", "x86"]))
            .and(PackageNeeds::built_for(&["arm"]));
        assert_eq!(both.platforms.as_deref(), Some(&["arm".to_string()][..]));
        assert!(both.met_by(&agent("arm", Some(8))));
        assert!(!both.met_by(&agent("x86", Some(8))));
        assert!(!both.met_by(&agent("arm", Some(7))));
        assert!(!both.met_by(&agent("arm", None)));

        // No target has the two packages, or no agent loads the two versions.
        let none = PackageNeeds::built_for(&["arm"]).and(PackageNeeds::built_for(&["x86"]));
        assert!(!none.met_by(&agent("arm", None)) && !none.met_by(&agent("x86", None)));
        let none = PackageNeeds::interface(7).and(PackageNeeds::interface(8));
        assert!(!none.met_by(&agent("arm", Some(7))) && !none.met_by(&agent("arm", Some(8))));

        assert!(PackageNeeds::default().met_by(&agent("arm", None)));
    }
}
