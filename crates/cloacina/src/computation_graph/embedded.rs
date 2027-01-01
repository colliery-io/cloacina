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

//! Runs one computation graph in embedded use with one call.
//!
//! Before, each embedded example had a `main()` block of about 60 lines. It
//! made four channels, an `AccumulatorContext` full of `None`s, a
//! `CompiledGraphFn` closure, an unused `manual_rx` and two `tokio::spawn`s.
//! The scheduler does all of that in `load_graph`. [`EmbeddedGraph`] gives the
//! same code a small surface for embedded use:
//!
//! ```ignore
//! let graph = EmbeddedGraph::spawn(my_graph_declaration()).await?;
//! graph.push("prices", &serde_json::json!({"symbol": "X", "px": 42.0})).await?;
//! // ... later
//! graph.shutdown().await;
//! ```
//!
//! You can still connect the parts by hand.

use serde::Serialize;

use crate::computation_graph::scheduler::{ComputationGraphDeclaration, ComputationGraphScheduler};
use crate::reactor::endpoints::EndpointRegistry;

/// A computation graph that runs in embedded use: its accumulators and its
/// reactor run, and [`push`](Self::push) sends events to them. A drop of the
/// value does NOT stop the graph. Call [`shutdown`](Self::shutdown).
pub struct EmbeddedGraph {
    scheduler: ComputationGraphScheduler,
    registry: EndpointRegistry,
    /// The tenant of the declaration, or `None` for the usual embedded graph
    /// with no tenant. The registry finds an endpoint by `(tenant, name)`, so
    /// a push must give the tenant that the scheduler used.
    tenant_id: Option<String>,
}

impl EmbeddedGraph {
    /// Starts `decl`: its accumulators, its reactor and its compiled graph
    /// function.
    ///
    /// The reactor has the default size limits
    /// ([`ReactorLimits::DEFAULT`](crate::reactor::limits::ReactorLimits::DEFAULT),
    /// CLOACINA-T-1380): one value 8 KiB, the queue of a `sequential`
    /// reactor 1 MiB. Use [`spawn_with_limits`](Self::spawn_with_limits) to
    /// change them.
    ///
    /// # Errors
    /// Returns an error text when the scheduler cannot load the graph.
    pub async fn spawn(decl: ComputationGraphDeclaration) -> Result<Self, String> {
        Self::spawn_with_limits(decl, crate::reactor::limits::ReactorLimits::DEFAULT).await
    }

    /// [`spawn`](Self::spawn) with `limits` in place of the defaults. A
    /// field of 0 turns that limit off;
    /// [`ReactorLimits::OFF`](crate::reactor::limits::ReactorLimits::OFF) turns all
    /// of them off.
    ///
    /// # Errors
    /// Returns an error text when the scheduler cannot load the graph.
    pub async fn spawn_with_limits(
        decl: ComputationGraphDeclaration,
        limits: crate::reactor::limits::ReactorLimits,
    ) -> Result<Self, String> {
        let registry = EndpointRegistry::new();
        let scheduler = ComputationGraphScheduler::new(registry.clone()).with_limits(limits);
        let tenant_id = decl.tenant_id.clone();
        scheduler.load_graph(decl).await?;
        Ok(Self {
            scheduler,
            registry,
            tenant_id,
        })
    }

    /// Sends an event to an accumulator by name, as JSON. The bytes are the
    /// same as those of an inject on the server, over WebSocket or REST.
    ///
    /// When the channel of the accumulator is full, the push waits for room. Do
    /// not push from the graph function of the same graph: the reactor makes
    /// room only after the function returns.
    ///
    /// # Errors
    /// Returns an error text when `event` does not serialize to JSON.
    /// Returns the error text of the registry when no accumulator has this name, or the
    /// accumulator stops before it takes the event.
    pub async fn push(&self, accumulator: &str, event: &impl Serialize) -> Result<(), String> {
        let bytes = serde_json::to_vec(event).map_err(|e| e.to_string())?;
        self.push_raw(accumulator, bytes).await
    }

    /// Sends encoded event bytes to an accumulator by name. It waits for room
    /// as [`push`](Self::push) does.
    ///
    /// # Errors
    /// Returns the error text of the registry when no accumulator has this name, or the
    /// accumulator stops before it takes the event.
    pub async fn push_raw(&self, accumulator: &str, bytes: Vec<u8>) -> Result<(), String> {
        self.registry
            .send_to_accumulator_waiting(
                accumulator,
                crate::reactor::endpoints::EndpointScope::of(self.tenant_id.as_deref()),
                bytes,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// The scheduler, for what this small surface does not do: a manual
    /// fire, health, or more graphs.
    pub fn scheduler(&self) -> &ComputationGraphScheduler {
        &self.scheduler
    }

    /// Stops the reactor and the accumulators.
    pub async fn shutdown(self) {
        self.scheduler.shutdown_all().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computation_graph::packaging_bridge::PassthroughAccumulatorFactory;
    use crate::computation_graph::scheduler::{AccumulatorDeclaration, ReactorDeclaration};
    use crate::reactor::runtime::{InputStrategy, ReactionMode};
    use cloacina_computation_graph::{CompiledGraphFn, GraphResult, InputCache};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// The smallest embedded use: one declaration, `EmbeddedGraph::spawn` and
    /// a push, with NO channels, contexts or spawns by hand. The reactor fires
    /// on the event, so the accumulators work from end to end.
    #[tokio::test]
    async fn minimal_embedded_author_fires() {
        let fires = Arc::new(AtomicU32::new(0));
        let fires_in_graph = fires.clone();
        let graph_fn: CompiledGraphFn = Arc::new(move |_cache: InputCache| {
            let fires = fires_in_graph.clone();
            Box::pin(async move {
                fires.fetch_add(1, Ordering::SeqCst);
                GraphResult::completed(vec![])
            })
        });

        let decl = ComputationGraphDeclaration {
            name: "embedded_min".to_string(),
            accumulators: vec![AccumulatorDeclaration {
                name: "events".to_string(),
                factory: Arc::new(PassthroughAccumulatorFactory),
            }],
            reactor: ReactorDeclaration {
                criteria: ReactionMode::WhenAny,
                strategy: InputStrategy::Latest,
                graph_fn,
                constructor: None,
            },
            tenant_id: None,
            reactor_name: None,
            topology: None,
        };

        let graph = EmbeddedGraph::spawn(decl).await.expect("spawn");
        graph
            .push("events", &serde_json::json!({"value": 42.0}))
            .await
            .expect("push");

        // The fire is async — poll briefly.
        for _ in 0..50 {
            if fires.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            fires.load(Ordering::SeqCst) > 0,
            "pushed event must fire the reactor through the embedded builder"
        );
        graph.shutdown().await;
    }
}
