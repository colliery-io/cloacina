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

//! CLOACINA-T-1382: a native provider for the reactive layer.
//!
//! - `quorum` is a reactor member: the rule of `cloacina-provider-quorum`,
//!   built for the host. The reactor fires when at least `required`
//!   accumulators hold a value.
//! - `ticks` is a stream accumulator member: it gives `count` values, then it
//!   stays open.
//!
//! Each member writes a marked line to stderr when its code runs, with the
//! program that runs it. A test reads the logs to see which process ran the
//! member.

#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint does not know.
#![allow(unexpected_cfgs)]

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

/// The mark of the reactor member in the log of the process that ran it.
pub const REACTOR_MEMBER_MARK: &str = "NATIVE_REACTOR_MEMBER_MARK";
/// The mark of the stream source in the log of the process that ran it.
pub const STREAM_SOURCE_MARK: &str = "NATIVE_STREAM_SOURCE_MARK";

/// The file name of the program that runs this library.
fn program() -> String {
    std::env::args()
        .next()
        .and_then(|arg| {
            std::path::Path::new(&arg)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

/// Fires when at least `required` accumulators hold a value.
#[constructor(
    kind = reactor,
    name = "quorum",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires when at least `required` accumulator boundaries are held (native).",
    author = "CLOACINA-T-1382"
)]
pub struct Quorum {
    /// How many held boundaries make a quorum.
    #[config]
    required: i64,
}

impl Quorum {
    fn evaluate(&self, boundaries_json: &str) -> Result<Option<String>, ConstructorError> {
        let boundaries: std::collections::HashMap<String, serde_json::Value> =
            serde_json::from_str(boundaries_json)
                .map_err(|e| ConstructorError::msg(format!("decode boundaries: {e}")))?;
        let held = boundaries.len() as i64;
        let fire = held >= self.required;
        eprintln!(
            "{REACTOR_MEMBER_MARK} {{\"held\": {held}, \"required\": {}, \"fire\": {fire}, \"process\": \"{}\"}}",
            self.required,
            program()
        );
        if fire {
            Ok(Some(
                serde_json::json!({ "quorum": held, "required": self.required }).to_string(),
            ))
        } else {
            Ok(None)
        }
    }
}

/// A stream source: `count` values `{"tick": n}`, one each 200 ms, then
/// keepalives.
#[constructor(
    kind = accumulator,
    mode = stream,
    name = "ticks",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Gives `count` boundary events, then stays open (native stream source).",
    author = "CLOACINA-T-1382"
)]
pub struct Ticks {
    /// How many values to give.
    #[config]
    count: u64,
}

impl Ticks {
    fn source(&self) -> impl Iterator<Item = String> + use<> {
        let count = self.count;
        eprintln!(
            "{STREAM_SOURCE_MARK} {{\"count\": {count}, \"process\": \"{}\"}}",
            program()
        );
        let mut given = 0u64;
        std::iter::from_fn(move || {
            if given < count {
                std::thread::sleep(std::time::Duration::from_millis(200));
                given += 1;
                Some(serde_json::json!({ "tick": given }).to_string())
            } else {
                // A keepalive: the stream stays open and gives no value.
                std::thread::sleep(std::time::Duration::from_millis(50));
                Some(String::new())
            }
        })
    }
}

constructor_provider!(
    name = "native-reactive-provider-fixture",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    reactor = [Quorum],
    stream_accumulator = [Ticks],
);
