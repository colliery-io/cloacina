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

//! CLOACINA-T-1292 — a PACKAGED trigger and reactor that provider members run.
//!
//! In a `packaged` build the cdylib cannot load a provider member. The trigger
//! records its reference in `get_trigger_metadata`, and the reactor in
//! `get_reactor_metadata`; the host loads each member from the package's
//! bundled providers. The paths are compile-time literals, so the test that
//! runs this fixture creates the file at exactly this path.

use cloacina_macros::{reactor, trigger};
use cloacina_workflow_plugin as cloacina;

#[trigger(
    on = "member_consumer",
    poll_interval = "1s",
    from = "cloacina-provider-sensor@0.1.0",
    constructor = "file_present",
    config = { path = "/tmp/cloacina-packaged-member-fixture/ready" },
    grants = { fs = ["ro:/tmp/cloacina-packaged-member-fixture"] },
)]
pub struct FixtureReady;

#[reactor(
    name = "member_gate",
    accumulators = [alpha, beta],
    criteria = when_any(alpha, beta),
    from = "cloacina-provider-quorum@0.1.0",
    constructor = "quorum",
    config = { required = 2 },
)]
pub struct MemberGate;

cloacina::package!();
