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

//! CLOACINA-T-1306 — an old synchronous WASM provider (cloacina 0.12.0,
//! interface version 1). Each member counts its calls in a static of the
//! instance: the count starts at 0 in each new instance.

#![allow(dead_code)]
#![allow(unexpected_cfgs)]

use std::sync::atomic::{AtomicU64, Ordering};

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

static RUNS: AtomicU64 = AtomicU64::new(0);
static POLLS: AtomicU64 = AtomicU64::new(0);

/// Sets `result` to `prefix` + `name`, and `run` to the number of runs in
/// this instance.
#[constructor(
    kind = task,
    name = "count_runs",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Prefixes `name` and counts the runs of this instance.",
    author = "CLOACINA-T-1306"
)]
pub struct CountRuns {
    #[config]
    prefix: String,
    #[param(required)]
    name: String,
}

impl CountRuns {
    fn execute(&self) -> Result<(), ConstructorError> {
        let run = RUNS.fetch_add(1, Ordering::SeqCst) + 1;
        self.set("result", format!("{}{}", self.prefix, self.name));
        self.set("run", run);
        Ok(())
    }
}

/// Fires each poll with `poll`, the number of polls of this instance.
#[constructor(
    kind = trigger,
    name = "count_polls",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires with the number of polls of this instance.",
    author = "CLOACINA-T-1306"
)]
pub struct CountPolls {
    #[config]
    label: String,
}

impl CountPolls {
    fn poll(&self) -> Result<bool, ConstructorError> {
        let poll = POLLS.fetch_add(1, Ordering::SeqCst) + 1;
        self.set("label", self.label.clone());
        self.set("poll", poll);
        Ok(true)
    }
}

constructor_provider!(
    name = "old-sync-provider",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    task = [CountRuns],
    trigger = [CountPolls],
);
