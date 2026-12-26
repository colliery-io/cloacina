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

//! Reactors that run outside this process (CLOACINA-T-1317, CLOACINA-A-0024).
//!
//! A server with the graph runner does not load a reactor and its
//! accumulators into its own scheduler. Its reconciler gives each reactor of
//! a package to a [`ReactorHost`], as data: what the package gives to the
//! reactor ([`HostedReactorPart`]). The host of the server keeps the parts of
//! one reactor together as a [`ReactorSpec`]. It gives the reactor to an agent
//! of the tenant and sends the agent a start.
//!
//! A process sets its host once, at its start ([`register_reactor_host`]).
//! A server with single trust sets no host. With no host, a reconciler loads
//! reactors into its scheduler, as before.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use cloacina_workflow_plugin::types::AccumulatorConfig;
use cloacina_workflow_plugin::{GraphPackageMetadata, ReactorPackageMetadata};
use serde::{Deserialize, Serialize};

/// What one package version gives to one reactor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostedReactorPart {
    /// The name of the reactor.
    pub reactor_name: String,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub package_version: String,
    /// The declaration of the reactor, when this package declares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactor: Option<ReactorPackageMetadata>,
    /// The graph of the package that the reactor fires, when the package has
    /// one. The accumulator settings and the input strategy of the manifest
    /// apply to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<GraphPackageMetadata>,
    /// The accumulator settings of the manifest, for the declaration of the
    /// reactor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accumulator_overrides: Vec<AccumulatorConfig>,
    /// A Python package: the module its import starts from
    /// (CLOACINA-T-1322).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_module: Option<String>,
}

impl HostedReactorPart {
    /// Whether the part brings the reactor itself: its declaration, or a
    /// graph that has a reactor of its own.
    pub fn declares_reactor(&self) -> bool {
        self.reactor.is_some()
            || self
                .graph
                .as_ref()
                .is_some_and(|g| g.trigger_reactor.is_none())
    }
}

/// Everything an agent needs to run one reactor, less the epoch and the
/// builds of the packages: the parts of each package, by package name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReactorSpec {
    /// The parts of the packages, sorted by package name.
    pub parts: Vec<HostedReactorPart>,
    /// The memory limit of the reactor's worker. Absent: the agent's default
    /// share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
}

impl ReactorSpec {
    /// Put `part` in the spec, in place of the part of the same package.
    pub fn with_part(mut self, part: HostedReactorPart) -> Self {
        self.parts.retain(|p| p.package_name != part.package_name);
        self.parts.push(part);
        self.parts
            .sort_by(|a, b| a.package_name.cmp(&b.package_name));
        self
    }

    /// Take the part of `package_name` out of the spec.
    pub fn without_package(mut self, package_name: &str) -> Self {
        self.parts.retain(|p| p.package_name != package_name);
        self
    }

    /// Whether the spec has a part of `package_name`.
    pub fn has_package(&self, package_name: &str) -> bool {
        self.parts.iter().any(|p| p.package_name == package_name)
    }

    /// The names of the accumulators that feed the reactor, sorted, each name
    /// once.
    pub fn accumulator_names(&self) -> Vec<String> {
        let names: std::collections::BTreeSet<String> = self
            .parts
            .iter()
            .flat_map(|part| {
                part.reactor
                    .iter()
                    .flat_map(|r| r.accumulators.iter())
                    .chain(part.graph.iter().flat_map(|g| g.accumulators.iter()))
            })
            .map(|a| a.name.clone())
            .collect();
        names.into_iter().collect()
    }

    /// Whether an accumulator of this name feeds the reactor.
    pub fn has_accumulator(&self, name: &str) -> bool {
        self.accumulator_names().iter().any(|n| n == name)
    }

    /// Whether an agent can run the reactor from this spec: a part brings
    /// the reactor. A spec with only graphs bound to a reactor that no
    /// loaded package declares waits for that package.
    pub fn runnable(&self) -> bool {
        self.parts.iter().any(HostedReactorPart::declares_reactor)
    }

    /// The spec as JSON with the keys of each object in order, so two equal
    /// specs give the same text.
    ///
    /// # Errors
    /// Returns the serde error text when the spec does not serialize to JSON.
    pub fn to_canonical_json(&self) -> Result<String, String> {
        let value = serde_json::to_value(self).map_err(|e| e.to_string())?;
        Ok(canonical(&value).to_string())
    }

    /// Reads a spec from JSON text.
    ///
    /// # Errors
    /// Returns an error text when `text` does not parse as a reactor spec.
    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("the reactor spec does not parse: {e}"))
    }
}

/// `value` with the keys of each object in order.
fn canonical(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for key in keys {
                out.insert(key.clone(), canonical(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Runs reactors outside the process that loads their packages.
#[async_trait]
pub trait ReactorHost: Send + Sync {
    /// The server loaded a package of `tenant`: run `part.reactor_name` with
    /// this part. A part that changes nothing does nothing, so every replica
    /// of a server can call it for the same package.
    async fn assign(&self, tenant: &str, part: HostedReactorPart) -> Result<(), String>;

    /// The server unloaded a package of `tenant`: take its parts out of every
    /// reactor. The host stops a reactor that no package declares any more.
    async fn remove_package(&self, tenant: &str, package_name: &str) -> Result<(), String>;
}

static REACTOR_HOST: OnceLock<Arc<dyn ReactorHost>> = OnceLock::new();

/// Sets the reactor host of this process. The first call wins, and a later
/// call has no effect. The server calls it once at start, before it makes a
/// runner.
pub fn register_reactor_host(host: Arc<dyn ReactorHost>) {
    let _ = REACTOR_HOST.set(host);
}

/// The reactor host of this process, when the process set one.
pub(crate) fn reactor_host() -> Option<Arc<dyn ReactorHost>> {
    REACTOR_HOST.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(package: &str, config: &[(&str, &str)], declares: bool) -> HostedReactorPart {
        HostedReactorPart {
            reactor_name: "rx".into(),
            package_name: package.into(),
            package_version: "1.0.0".into(),
            reactor: declares.then(|| ReactorPackageMetadata {
                name: "rx".into(),
                package_name: package.into(),
                reaction_mode: "when_any".into(),
                accumulators: Vec::new(),
                criteria_accumulators: Vec::new(),
                member: None,
            }),
            graph: None,
            accumulator_overrides: vec![AccumulatorConfig {
                name: "alpha".into(),
                accumulator_type: "stream".into(),
                config: config
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }],
            entry_module: None,
        }
    }

    #[test]
    fn equal_specs_give_the_same_text_whatever_the_order() {
        let one = ReactorSpec::default()
            .with_part(part("b", &[("x", "1"), ("y", "2"), ("z", "3")], false))
            .with_part(part("a", &[], true));
        let two = ReactorSpec::default()
            .with_part(part("a", &[], true))
            .with_part(part("b", &[("z", "3"), ("y", "2"), ("x", "1")], false));
        let text = one.to_canonical_json().unwrap();
        assert_eq!(text, two.to_canonical_json().unwrap());

        // A part replaces the part of the same package.
        let three =
            ReactorSpec::from_json(&text)
                .unwrap()
                .with_part(part("b", &[("x", "9")], false));
        assert_eq!(three.parts.len(), 2);
        assert_ne!(three.to_canonical_json().unwrap(), text);
    }

    #[test]
    fn a_spec_runs_only_when_a_part_brings_the_reactor() {
        let spec = ReactorSpec::default()
            .with_part(part("publisher", &[], true))
            .with_part(part("subscriber", &[], false));
        assert!(spec.runnable());
        let left = spec.without_package("publisher");
        assert!(left.has_package("subscriber"));
        assert!(!left.runnable());
        assert!(!ReactorSpec::default().runnable());
    }
}
