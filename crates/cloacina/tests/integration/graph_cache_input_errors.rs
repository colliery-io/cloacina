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

//! CLOACINA-T-1212: a cache input that does not deserialize to the type of
//! its node fails the traversal with a `GraphError` that names the input. A
//! missing input is still `None`.

use cloacina::computation_graph::types::{
    GraphError, GraphResult, InputCache, SourceName, serialize,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub value: f64,
}

#[cloacina_macros::reactor(
    name = "t1212_reactor",
    accumulators = [t1212_price],
    criteria = when_any(t1212_price),
)]
pub struct T1212Reactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("t1212_reactor"),
    graph = {
        t1212_entry(t1212_price) -> t1212_out,
    }
)]
pub mod t1212_graph {
    use super::*;

    pub async fn t1212_entry(price: Option<&Price>) -> Price {
        Price {
            value: price.map(|p| p.value).unwrap_or(-1.0),
        }
    }

    pub async fn t1212_out(input: &Price) -> Price {
        input.clone()
    }
}

#[tokio::test]
async fn a_cache_input_of_the_wrong_type_fails_the_traversal() {
    let mut cache = InputCache::new();
    // One byte: not a `Price` (an f64 needs eight).
    cache.update(SourceName::new("t1212_price"), serialize(&true).unwrap());

    match t1212_graph_compiled(&cache).await {
        GraphResult::Error(GraphError::Deserialization(message)) => {
            assert!(message.contains("t1212_price"), "{message}");
        }
        GraphResult::Error(other) => panic!("another error: {other}"),
        GraphResult::Completed { .. } => {
            panic!("a cache input of the wrong type must fail the traversal, not read as None")
        }
    }
}

#[tokio::test]
async fn a_missing_cache_input_is_none() {
    let result = t1212_graph_compiled(&InputCache::new()).await;
    match result {
        GraphResult::Completed { outputs, .. } => {
            let price = outputs[0].downcast_ref::<Price>().expect("a Price");
            assert_eq!(price.value, -1.0);
        }
        GraphResult::Error(e) => panic!("a missing input is None, not an error: {e}"),
    }
}
