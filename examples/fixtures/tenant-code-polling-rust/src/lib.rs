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

//! A graph fed by polling accumulators of a Rust package (CLOACINA-T-1378).
//!
//! A host calls each poll function on its interval through the package's
//! plugin interface (`invoke_accumulator_poll`).
//!
//! - `tc_rate` gives a value at each poll, and writes a marked line to stderr
//!   with the program that runs it, so a test can see which process polled.
//! - `tc_flaky` panics at each odd poll and gives a value at each even poll.
//! - `tc_slow` has a time limit of 1 s. Its first poll waits 30 s; each later
//!   poll gives a value at once.
//!
//! A poll that panics or passes its limit gives no value; the next interval
//! polls again.

use std::sync::atomic::{AtomicU64, Ordering};

use cloacina_macros::{polling_accumulator, reactor};
use cloacina_workflow_plugin as cloacina_plugin;
use serde::{Deserialize, Serialize};

cloacina_plugin::package!();

/// The mark of a poll in the log of the process that ran it.
pub const POLL_MARKER: &str = "TENANT_CODE_RUST_ACCUMULATOR_MARK";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Polled {
    /// The accumulator that polled.
    pub source: String,
    /// The number of the poll, from 1, in this load of the library.
    pub poll: u64,
}

static RATE_POLLS: AtomicU64 = AtomicU64::new(0);
static FLAKY_POLLS: AtomicU64 = AtomicU64::new(0);
static SLOW_POLLS: AtomicU64 = AtomicU64::new(0);

#[polling_accumulator(interval = "5s")]
pub async fn tc_rate() -> Option<Polled> {
    let poll = RATE_POLLS.fetch_add(1, Ordering::SeqCst) + 1;
    let process = std::env::args()
        .next()
        .and_then(|arg| {
            std::path::Path::new(&arg)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "unknown".to_string());
    eprintln!("{POLL_MARKER} {{\"poll\": {poll}, \"process\": \"{process}\"}}");
    Some(Polled {
        source: "tc_rate".to_string(),
        poll,
    })
}

#[polling_accumulator(interval = "5s")]
pub async fn tc_flaky() -> Option<Polled> {
    let poll = FLAKY_POLLS.fetch_add(1, Ordering::SeqCst) + 1;
    if poll % 2 == 1 {
        panic!("tc_flaky fails at poll {poll}");
    }
    Some(Polled {
        source: "tc_flaky".to_string(),
        poll,
    })
}

#[polling_accumulator(interval = "5s", timeout = "1s")]
pub async fn tc_slow() -> Option<Polled> {
    let poll = SLOW_POLLS.fetch_add(1, Ordering::SeqCst) + 1;
    if poll == 1 {
        cloacina_workflow::__private::tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
    Some(Polled {
        source: "tc_slow".to_string(),
        poll,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Seen {
    pub rate: Option<u64>,
    pub flaky: Option<u64>,
    pub slow: Option<u64>,
}

#[reactor(
    name = "tenant_code_polling_rs_rx",
    accumulators = [tc_rate, tc_flaky, tc_slow],
    criteria = when_any(tc_rate, tc_flaky, tc_slow),
)]
pub struct TenantCodePollingReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("tenant_code_polling_rs_rx"),
    graph = {
        consume(tc_rate, tc_flaky, tc_slow) -> output,
    }
)]
pub mod tenant_code_polling_rs {
    use super::*;

    pub async fn consume(
        tc_rate: Option<&Polled>,
        tc_flaky: Option<&Polled>,
        tc_slow: Option<&Polled>,
    ) -> Seen {
        Seen {
            rate: tc_rate.map(|p| p.poll),
            flaky: tc_flaky.map(|p| p.poll),
            slow: tc_slow.map(|p| p.poll),
        }
    }

    pub async fn output(seen: &Seen) -> Seen {
        seen.clone()
    }
}
