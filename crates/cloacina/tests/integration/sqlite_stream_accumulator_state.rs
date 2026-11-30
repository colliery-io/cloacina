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

//! CLOACINA-T-1228: the state of `#[stream_accumulator(state = T)]` is saved
//! after each event and loaded when the accumulator starts again.

use cloacina::computation_graph::accumulator::{
    AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, CheckpointHandle,
    accumulator_runtime, shutdown_signal,
};
use cloacina::computation_graph::types::{SourceName, deserialize};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sale {
    pub amount: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Total {
    pub sum: f64,
    pub count: u32,
}

#[cloacina_macros::stream_accumulator(type = "kafka", topic = "sales", state = Total)]
fn add_sale(event: Sale, state: &mut Total) -> Total {
    state.sum += event.amount;
    state.count += 1;
    state.clone()
}

async fn test_dal() -> cloacina::dal::unified::DAL {
    let url = format!(
        "file:stream_state_{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let db = cloacina::database::Database::new(&url, "", 5);
    db.run_migrations().await.expect("migrations");
    cloacina::dal::unified::DAL::new(db)
}

/// Run the accumulator from its initial state, send `amounts`, and give the
/// last boundary. The accumulator is stopped before this returns.
async fn run_once(dal: &cloacina::dal::unified::DAL, amounts: &[f64]) -> Total {
    let (boundary_tx, mut boundary_rx) = tokio::sync::mpsc::channel(16);
    let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(16);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();
    let ctx = AccumulatorContext {
        output: BoundarySender::new(boundary_tx, SourceName::new("add_sale")),
        name: "add_sale".to_string(),
        shutdown: shutdown_rx,
        checkpoint: Some(CheckpointHandle::new(
            dal.clone(),
            "sales_graph".to_string(),
            "add_sale".to_string(),
        )),
        health: None,
    };
    let handle = tokio::spawn(accumulator_runtime(
        AddSaleAccumulator::new(Total { sum: 0.0, count: 0 }),
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    let mut last = None;
    for amount in amounts {
        let event = serde_json::to_vec(&Sale { amount: *amount }).unwrap();
        socket_tx.send(event).await.unwrap();
        let (_, bytes) =
            tokio::time::timeout(std::time::Duration::from_secs(5), boundary_rx.recv())
                .await
                .expect("a boundary in time")
                .expect("boundary channel open");
        last = Some(deserialize::<Total>(&bytes).unwrap());
    }

    shutdown_tx.send(true).unwrap();
    handle.await.unwrap();
    last.expect("at least one event")
}

#[tokio::test]
async fn stream_accumulator_state_survives_a_restart() {
    let dal = test_dal().await;

    let first = run_once(&dal, &[1.0, 2.0]).await;
    assert_eq!(first, Total { sum: 3.0, count: 2 });

    // A new accumulator on the same checkpoint goes on from the saved state.
    let second = run_once(&dal, &[4.0]).await;
    assert_eq!(
        second,
        Total { sum: 7.0, count: 3 },
        "the restarted accumulator should start from the saved state"
    );
}
