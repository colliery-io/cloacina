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

//! The hold on the first fire of a reactor (CLOACINA-T-1796).
//!
//! A reactor and the graphs that it fires can come from different packages.
//! The packages load one after the other. When a reactor fires
//! before the bind of a graph, that graph does not get the events of the fire.
//!
//! Two rules keep the first fire back:
//! - A loader that loads more than one package takes a [`LoadHold`] for the
//!   time of its load. A reactor that starts in that time fires when the loader
//!   drops the hold. See [`ComputationGraphScheduler::hold_first_fires`].
//! - With no loader, a reactor that restored events waits for its first graph.
//!
//! Each wait has a limit, so a graph that does not come back does not stop the
//! reactor. During the wait, the reactor takes events and stores them.
//!
//! [`ComputationGraphScheduler::hold_first_fires`]:
//!     crate::computation_graph::scheduler::ComputationGraphScheduler::hold_first_fires

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{RwLock, watch};

use super::runtime::CompiledGraphFn;

/// The longest wait for a loader. A load of packages ends by itself, so this
/// limit is for a load that hangs.
const LOADER_LIMIT: Duration = Duration::from_secs(300);

/// The longest wait for the first graph, with no loader.
const FIRST_GRAPH_LIMIT: Duration = Duration::from_secs(10);

/// How often the reactor looks for its first graph.
const FIRST_GRAPH_POLL: Duration = Duration::from_millis(50);

/// A load of packages that runs now. The reactors that start in the time of
/// the hold fire after its drop.
#[must_use = "the hold ends at its drop"]
pub struct LoadHold {
    _open: watch::Sender<()>,
}

/// The holds of the loads that run now, each with its tenant.
#[derive(Default)]
pub(crate) struct LoadHolds {
    holds: std::sync::Mutex<Vec<(Option<String>, watch::Receiver<()>)>>,
}

impl LoadHolds {
    /// Takes a hold for a load of the packages of `tenant`.
    pub(crate) fn take(&self, tenant: Option<&str>) -> LoadHold {
        let (open, closed) = watch::channel(());
        let mut holds = self.holds.lock().unwrap_or_else(|e| e.into_inner());
        holds.retain(|(_, hold)| hold.has_changed().is_ok());
        holds.push((tenant.map(str::to_string), closed));
        LoadHold { _open: open }
    }

    /// The holds that a reactor of `tenant` waits for. A graph of each tenant
    /// can bind to a reactor with no tenant, so that reactor waits for each
    /// load.
    pub(crate) fn of(&self, tenant: Option<&str>) -> Vec<watch::Receiver<()>> {
        let holds = self.holds.lock().unwrap_or_else(|e| e.into_inner());
        holds
            .iter()
            .filter(|(of, hold)| {
                (tenant.is_none() || of.is_none() || of.as_deref() == tenant)
                    && hold.has_changed().is_ok()
            })
            .map(|(_, hold)| hold.clone())
            .collect()
    }
}

/// What a reactor waits for before its first fire.
#[derive(Default)]
pub(crate) struct StartHold {
    loads: Vec<watch::Receiver<()>>,
    /// The graphs of the reactor. `None` when the reactor does not wait for
    /// its first graph.
    graphs: Option<Arc<RwLock<HashMap<String, CompiledGraphFn>>>>,
}

impl StartHold {
    /// The hold of a reactor that a load starts.
    pub(crate) fn at_load(
        loads: Vec<watch::Receiver<()>>,
        graphs: Arc<RwLock<HashMap<String, CompiledGraphFn>>>,
    ) -> Self {
        Self {
            loads,
            graphs: Some(graphs),
        }
    }

    /// The hold of a reactor that the supervisor starts again. It has its
    /// graphs, but for those of a load that still runs.
    pub(crate) fn at_restart(loads: Vec<watch::Receiver<()>>) -> Self {
        Self {
            loads,
            graphs: None,
        }
    }

    /// Waits until the reactor can fire. `restored` tells if the reactor has
    /// stored events to run.
    pub(crate) async fn wait(self, reactor: &str, restored: bool) {
        if !self.loads.is_empty() {
            let ended = async {
                for mut load in self.loads {
                    // Nothing is sent: the change is the drop of the sender.
                    while load.changed().await.is_ok() {}
                }
            };
            if tokio::time::timeout(LOADER_LIMIT, ended).await.is_err() {
                tracing::warn!(
                    reactor,
                    "the load of the packages did not end in {LOADER_LIMIT:?}: the reactor fires with the graphs that it has"
                );
            }
            return;
        }
        let Some(graphs) = self.graphs.filter(|_| restored) else {
            return;
        };
        let bound = async {
            while graphs.read().await.is_empty() {
                tokio::time::sleep(FIRST_GRAPH_POLL).await;
            }
        };
        if tokio::time::timeout(FIRST_GRAPH_LIMIT, bound)
            .await
            .is_err()
        {
            tracing::info!(
                reactor,
                "no graph bound to the reactor in {FIRST_GRAPH_LIMIT:?}: it runs its stored events"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reactor_waits_for_the_loads_of_its_tenant() {
        let holds = LoadHolds::default();
        let acme = holds.take(Some("acme"));
        assert_eq!(holds.of(Some("acme")).len(), 1);
        assert_eq!(holds.of(Some("globex")).len(), 0);
        assert_eq!(holds.of(None).len(), 1);
        drop(acme);
        assert_eq!(holds.of(Some("acme")).len(), 0);
        let _embedded = holds.take(None);
        assert_eq!(holds.of(Some("globex")).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn each_wait_has_a_limit() {
        let holds = LoadHolds::default();
        let _hangs = holds.take(None);
        let start = tokio::time::Instant::now();
        StartHold::at_load(holds.of(None), Arc::default())
            .wait("r", false)
            .await;
        assert_eq!(start.elapsed().as_secs(), LOADER_LIMIT.as_secs());

        let start = tokio::time::Instant::now();
        StartHold::at_load(vec![], Arc::default())
            .wait("r", true)
            .await;
        assert_eq!(start.elapsed().as_secs(), FIRST_GRAPH_LIMIT.as_secs());

        let start = tokio::time::Instant::now();
        StartHold::at_load(vec![], Arc::default())
            .wait("r", false)
            .await;
        StartHold::at_restart(vec![]).wait("r", true).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
