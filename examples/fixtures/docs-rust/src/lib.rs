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

//! Docs fixture (CLOACINA-T-1531): a workflow, a reactor with two
//! accumulators, and a reactor-bound computation graph, each with the
//! author's doc. The compiler reads the docs at build time, and the API
//! gives them to the UI.

use cloacina_macros::{reactor, state_accumulator, task, workflow};
use cloacina_workflow::{Context, TaskError};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

use cloacina_workflow_plugin as cloacina;

cloacina::package!();

// --- Reactor and accumulators ---

/// what: the last five readings.
///
/// why: an operator reads the recent values when a graph result looks wrong.
#[state_accumulator(capacity = 5)]
pub fn history() -> VecDeque<u64> {
    VecDeque::new()
}

/// what: fires the graph on each new reading.
///
/// why: the graph must answer each reading at once, so the reactor does not
/// wait for both accumulators.
#[reactor(
    name = "docs_reactor",
    accumulators = [alpha, history],
    criteria = when_any(alpha, history),
)]
pub struct DocsReactor;

// --- Boundary types ---

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AlphaIn {
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Doubled {
    pub doubled: f64,
}

// --- Reactor-bound computation graph ---

/// # Doubler
///
/// Doubles each reading of `alpha`.
///
/// ```mermaid
/// graph LR
///   alpha --> compute --> output
/// ```
#[cloacina_macros::computation_graph(
    trigger = reactor("docs_reactor"),
    graph = {
        compute(alpha) -> output,
    }
)]
pub mod docs_graph {
    use super::*;

    pub async fn compute(alpha: Option<&AlphaIn>) -> Doubled {
        Doubled {
            doubled: alpha.map(|a| a.value * 2.0).unwrap_or(0.0),
        }
    }

    pub async fn output(input: &Doubled) -> Doubled {
        input.clone()
    }
}

// --- Workflow ---

/// # Docs workflow
///
/// Extracts a batch, then loads it.
///
/// ```mermaid
/// graph LR
///   extract --> load
/// ```
#[workflow(name = "docs_workflow", description = "Docs fixture workflow")]
pub mod docs_wf {
    use super::*;

    /// what: stages the batch.
    ///
    /// - reads the source
    /// - marks the context
    ///
    /// why: the load reads only a staged batch.
    #[task(retry_attempts = 0)]
    pub async fn extract(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("docs_extracted", serde_json::json!(true))?;
        Ok(())
    }

    /// Loads the staged batch.
    #[task(dependencies = ["extract"], retry_attempts = 0)]
    pub async fn load(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("docs_loaded", serde_json::json!(true))?;
        Ok(())
    }
}
