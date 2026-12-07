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

//! A reactor that a native provider member runs (CLOACINA-T-1382).
//!
//! The reactor's own criteria are `when_any`: with no member, the first value
//! of either accumulator fires it. The member `quorum` of
//! `native-reactive-provider-fixture` decides in place of the criteria, with
//! `required = 2`: the reactor fires only when the two accumulators hold a
//! value.

use cloacina_macros::reactor;
use cloacina_workflow_plugin as cloacina_plugin;
use serde::{Deserialize, Serialize};

cloacina_plugin::package!();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reading {
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sum {
    pub sum: f64,
}

#[reactor(
    name = "tenant_code_member_rx",
    accumulators = [tm_alpha, tm_beta],
    criteria = when_any(tm_alpha, tm_beta),
    from = "native-reactive-provider-fixture@0.1.0",
    constructor = "quorum",
    config = { required = 2 },
)]
pub struct TenantCodeMemberReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("tenant_code_member_rx"),
    graph = {
        combine(tm_alpha, tm_beta) -> output,
    }
)]
pub mod tenant_code_member {
    use super::*;

    pub async fn combine(tm_alpha: Option<&Reading>, tm_beta: Option<&Reading>) -> Sum {
        Sum {
            sum: tm_alpha.map(|r| r.value).unwrap_or(0.0) + tm_beta.map(|r| r.value).unwrap_or(0.0),
        }
    }

    pub async fn output(sum: &Sum) -> Sum {
        sum.clone()
    }
}
