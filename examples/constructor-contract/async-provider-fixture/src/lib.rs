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

//! CLOACINA-T-1305 — a WASM provider whose members wait, built for
//! `wasm32-wasip3` (WASI 0.3).
//!
//! * `nap` (task, `async fn`): waits `ms` milliseconds on the WASI 0.3 clock.
//! * `read_text` (task, `async fn`): reads the file `path` through the
//!   WASI 0.3 filesystem (`via = "wasi"`) or through Rust `std::fs`
//!   (`via = "std"`). The host's grants decide which paths it can open.
//! * `shout` (task, `fn`): a sync member in the same provider.
//! * `slow_tick` (trigger, `async fn`): waits `ms` milliseconds, then fires
//!   with `tick`, the number of polls of this instance.
//!
//! On the host (the `emit_manifest` build) only the structs and the manifest
//! are used; the member bodies are for the wasm build.

#![allow(dead_code)]
#![allow(unexpected_cfgs)]

use std::sync::atomic::{AtomicU64, Ordering};

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Wait `ms` milliseconds on the WASI 0.3 monotonic clock. No host thread is
/// held while the guest waits.
#[cfg(target_arch = "wasm32")]
async fn wait_ms(ms: u64) {
    wasip3::clocks::monotonic_clock::wait_for(ms * 1_000_000).await;
}

#[cfg(not(target_arch = "wasm32"))]
async fn wait_ms(_ms: u64) {}

/// Read a file through the WASI 0.3 filesystem: find the preopen that holds
/// `path`, open the file under it, and read it to the end.
#[cfg(target_arch = "wasm32")]
async fn read_wasi(path: &str) -> Result<String, String> {
    use wasip3::filesystem::types::{DescriptorFlags, OpenFlags, PathFlags};

    let (dir, rest) = wasip3::filesystem::preopens::get_directories()
        .into_iter()
        .find_map(|(dir, guest)| {
            let rest = path.strip_prefix(guest.trim_end_matches('/'))?;
            let rest = rest.strip_prefix('/')?;
            Some((dir, rest.to_string()))
        })
        .ok_or_else(|| format!("no preopen holds {path}"))?;
    let file = dir
        .open_at(
            PathFlags::empty(),
            rest,
            OpenFlags::empty(),
            DescriptorFlags::READ,
        )
        .await
        .map_err(|e| format!("open {path}: {e:?}"))?;
    let (stream, done) = file.read_via_stream(0);
    let bytes = stream.collect().await;
    done.await.map_err(|e| format!("read {path}: {e:?}"))?;
    String::from_utf8(bytes).map_err(|e| format!("{path} is not UTF-8: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
async fn read_wasi(_path: &str) -> Result<String, String> {
    Err("the WASI 0.3 filesystem is for the wasm build".into())
}

/// Waits `ms` milliseconds, then sets `slept_ms`.
#[constructor(
    kind = task,
    name = "nap",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Waits `ms` milliseconds on the WASI 0.3 clock, then sets `slept_ms`.",
    author = "CLOACINA-T-1305"
)]
pub struct Nap {
    #[param(required)]
    ms: u64,
}

impl Nap {
    async fn execute(&self) -> Result<(), ConstructorError> {
        wait_ms(self.ms).await;
        self.set("slept_ms", self.ms);
        Ok(())
    }
}

/// Reads the file `path` and sets `text`. `via` is `wasi` (the WASI 0.3
/// filesystem) or `std` (Rust `std::fs`).
#[constructor(
    kind = task,
    name = "read_text",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Reads the file `path` and sets `text`.",
    author = "CLOACINA-T-1305"
)]
pub struct ReadText {
    #[param(required)]
    path: String,
    #[param(required)]
    via: String,
}

impl ReadText {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let text = match self.via.as_str() {
            "wasi" => read_wasi(&self.path).await.map_err(ConstructorError::msg)?,
            "std" => std::fs::read_to_string(&self.path)
                .map_err(|e| ConstructorError::msg(format!("read {}: {e}", self.path)))?,
            other => return Err(ConstructorError::msg(format!("unknown via `{other}`"))),
        };
        self.set("text", text);
        Ok(())
    }
}

/// A sync member: sets `result` to `name` in capitals.
#[constructor(
    kind = task,
    name = "shout",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Sets `result` to `name` in capitals.",
    author = "CLOACINA-T-1305"
)]
pub struct Shout {
    #[param(required)]
    name: String,
}

impl Shout {
    fn execute(&self) -> Result<(), ConstructorError> {
        self.set("result", self.name.to_uppercase());
        Ok(())
    }
}

/// Waits `ms` milliseconds, then fires with `tick`, the number of polls of
/// this instance, and keeps it as the cursor.
#[constructor(
    kind = trigger,
    name = "slow_tick",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Waits `ms` milliseconds, then fires with the number of polls of this instance.",
    author = "CLOACINA-T-1305"
)]
pub struct SlowTick {
    #[config]
    ms: u64,
}

impl SlowTick {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        wait_ms(self.ms).await;
        let tick = TICKS.fetch_add(1, Ordering::SeqCst) + 1;
        self.set("tick", tick);
        self.set_cursor(tick);
        Ok(true)
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [Nap, ReadText, Shout],
    trigger = [SlowTick],
);
