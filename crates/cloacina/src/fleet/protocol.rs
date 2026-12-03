/*
 *  Copyright 2025-2026 Colliery Software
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

//! Wire types for the execution-agent fleet protocol (CLOACI-T-0631).
//!
//! ## Direction split
//!
//! - **Server → agent**: rides the substrate (S-0012 / T-0626 / T-0627).
//!   `cloacina::delivery::ServerMessage::Push` with `kind == WORK_PACKET_KIND`
//!   carries a JSON-serialized [`WorkPacket`]. Agents subscribe by connecting
//!   to `/v1/ws/delivery/{AGENT_RECIPIENT_PREFIX}{agent_id}` and acking each
//!   pushed packet on receipt with the substrate `ClientMessage::Ack`.
//! - **Agent → server**: REST POSTs ([`AgentRegisterRequest`],
//!   [`AgentHeartbeatRequest`], [`AgentResultRequest`]). The substrate
//!   envelope is intentionally narrow — extending its `ClientMessage` with
//!   fleet-specific frames would couple substrate generality to fleet
//!   internals.
//!
//! ## Idempotency + at-least-once
//!
//! Inherited from the substrate. Agents must tolerate seeing the same
//! [`WorkPacket`] more than once (after a disconnect/reconnect, after a
//! sweeper redelivery). The server's `FleetExecutor` reconciliation handles
//! result-frame idempotency by way of the shared
//! [`crate::executor::TaskResultHandler`] (T-0630).
//!
//! ## OQ-6: target-triple fail-closed
//!
//! Every [`ArtifactRef`] carries the cdylib's `build_target_triple`; every
//! [`AgentRegisterRequest`] carries the agent's own `target_triple`. The
//! agent refuses (returns [`AgentOutcome::Refused`] with
//! [`RefusalReason::TargetTripleMismatch`]) rather than attempting a
//! cross-target `dlopen` that would crash mysteriously. v1 fleet is
//! homogeneous; this is the guard that makes a misconfiguration loud.

use crate::retry::RetryHint;
use serde::{Deserialize, Serialize};

/// Wire-protocol version for the agent fleet. Bumped on backwards-incompatible
/// changes. Every frame carries it so peers can negotiate (or refuse).
pub const AGENT_PROTOCOL_VERSION: u32 = 1;

/// The lowest agent protocol number the server accepts (CLOACINA-T-1086).
/// The number moves only at a minor release, and this stays at the previous
/// minor's number for one minor, so an agent of the previous minor keeps
/// working.
pub const MIN_AGENT_PROTOCOL_VERSION: u32 = 1;

/// The plugin interface version of the packaged Rust workflows this build
/// loads: the `version` of `#[fidius::plugin_interface]` on `CloacinaPlugin`
/// (CLOACINA-T-1086). A compiler records it on each Rust package it builds;
/// an agent reports it at register; dispatch sends a package only to an agent
/// with the same number.
pub const PLUGIN_INTERFACE_VERSION: u32 =
    cloacina_workflow_plugin::__fidius_CloacinaPlugin::CloacinaPlugin_INTERFACE_VERSION;

/// Substrate envelope `kind` value used when a `ServerMessage::Push` carries
/// a [`WorkPacket`]. Constants here keep the magic string out of call sites.
pub const WORK_PACKET_KIND: &str = "agent_work";

/// Substrate push `kind` for a whole-graph firing dispatched to an agent
/// (CLOACI-T-0722). Payload = a serialized [`GraphWorkPacket`].
pub const GRAPH_PACKET_KIND: &str = "agent_graph";

/// Substrate push `kind` for a [`CancelPacket`] (CLOACINA-T-1028): the server
/// gave up on a dispatch and asks the agent to stop its worker. An agent from
/// before this kind acks the push and ignores it.
pub const CANCEL_PACKET_KIND: &str = "agent_cancel";

/// Substrate recipient prefix for agent connections. The full recipient
/// string for an agent is `format!("{}{}", AGENT_RECIPIENT_PREFIX, agent_id)`.
pub const AGENT_RECIPIENT_PREFIX: &str = "agent:";

/// Default suggested heartbeat interval the server returns to a registering
/// agent if no operator override is configured.
pub const DEFAULT_HEARTBEAT_INTERVAL_SECONDS: u32 = 15;

/// How long the server waits for a task's report past the task's time limit
/// (CLOACINA-T-1014). The agent's clock starts after it took the packet and
/// loaded the package, and its report needs a moment to arrive.
pub const RESULT_WAIT_GRACE_SECONDS: u64 = 30;

/// How much longer the server waits for a report past the time limit and the
/// grace while the agent still holds the packet (CLOACINA-T-1251). At the end
/// of the grace the server sends the cancel, which stops a task still
/// running, so a packet the agent still holds is a finished result that it
/// cannot deliver yet: the server or its database is away. The agent keeps
/// the result and tries again until this window ends too.
pub const LATE_REPORT_WINDOW_SECONDS: u64 = 900;

/// Best-effort host target triple. v1 simplification: `<arch>-<os>` derived
/// from `std::env::consts` — doesn't distinguish glibc vs musl, etc. Both
/// the server (when stamping `ArtifactRef::build_target_triple`) and the
/// agent (when reporting its own `target_triple` and doing the fail-closed
/// comparison) use this same function so the OQ-6 check is exact-string.
/// Per-artifact full-triple tracking is future work.
pub fn host_target_triple() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

// ─────────────────────────────────────────────────────────────────────────
// Registration: POST /v1/agent/register
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRegisterRequest {
    pub protocol_version: u32,
    /// Caller-chosen agent id (e.g. hostname + pid hash). If `None` the server
    /// assigns a fresh one and returns it in [`AgentRegisterResponse::agent_id`].
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Maximum concurrent tasks this agent will accept.
    pub max_concurrency: u32,
    /// Target triple the agent is running on (e.g. `aarch64-apple-darwin`).
    /// OQ-6 fail-closed: the `FleetExecutor` only assigns work whose
    /// `ArtifactRef::build_target_triple` matches this.
    pub target_triple: String,
    /// Free-form capability tags the `FleetExecutor` can route on
    /// (e.g. `gpu`, `large_memory`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// CLOACI-T-0861 (superseded by `ephemeral_key_pool`) — a single ephemeral
    /// X25519 **public** key (base64 standard). Retained for wire back-compat
    /// with a pre-pool agent; a modern agent leaves this `None` and advertises
    /// `ephemeral_key_pool` instead. `None` + empty pool ⇒ the agent advertised
    /// no key and the server MUST NOT wrap secrets to it.
    #[serde(default)]
    pub ephemeral_public_key: Option<String>,

    /// CLOACI-T-0861 / I-0133 **D-5 (one-time key pool)** — a pool of one-time
    /// ephemeral X25519 public keys, each with a `key_id`. The server persists
    /// this pool against the agent and CONSUMES exactly one entry per
    /// secret-bearing dispatch (wrapping that execution's secrets to it, stamping
    /// the `key_id` on the [`WorkPacket::secret_key_id`]); the agent holds the
    /// paired private keys and, on receiving the packet, unwraps ONCE with the
    /// matching key then discards it. This gives true per-execution forward
    /// secrecy over the push protocol (no per-dispatch round-trip needed). The
    /// agent tops the pool up via [`AgentKeyReplenishRequest`] when the server
    /// signals low ([`AgentHeartbeatResponse::replenish_keys`]) or proactively.
    #[serde(default)]
    pub ephemeral_key_pool: Vec<EphemeralKeyEntry>,

    /// CLOACINA-T-1027 — the agent's total CPU in millicores (`--cpu` /
    /// `CLOACINA_AGENT_CPU`). `None` ⇒ the agent reports none, and the server
    /// packs it by its slot count only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millis: Option<u64>,
    /// CLOACINA-T-1027 — the memory the agent offers to tasks, in bytes:
    /// `--memory` / `CLOACINA_AGENT_MEMORY` less the agent's own share
    /// (`--reserved-memory`, CLOACINA-T-1028). `None` as above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,

    /// CLOACINA-T-1086 — the agent's release (`0.14.1`). The server accepts
    /// its own minor and the one before. `None`: an agent from before the
    /// field, which counts as 0.12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// CLOACINA-T-1086 — the plugin interface version of the Rust packages
    /// the agent loads ([`PLUGIN_INTERFACE_VERSION`]). `None`: the agent gets
    /// no Rust package that has a recorded interface version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_interface_version: Option<u32>,
}

/// CLOACI-T-0861 / D-5 — one entry in an agent's one-time ephemeral key pool.
///
/// The `key_id` is an opaque agent-minted handle (a UUID) the server stamps onto
/// the dispatch it wraps to that key; the agent uses it to find the matching
/// private key. `public_key_b64` is the serialized X25519 public key (base64
/// standard). A pool entry is used AT MOST ONCE end to end: the server consumes
/// it for a single dispatch, the agent unwraps once and discards the private key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EphemeralKeyEntry {
    /// Opaque one-time handle (agent-minted UUID).
    pub key_id: String,
    /// Serialized X25519 public key, base64 (standard).
    pub public_key_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRegisterResponse {
    pub protocol_version: u32,
    /// The id the `FleetExecutor` will use to address this agent. The agent
    /// MUST connect to the substrate WS at
    /// `/v1/ws/delivery/{AGENT_RECIPIENT_PREFIX}{agent_id}`.
    pub agent_id: String,
    /// Server-suggested heartbeat cadence. The agent should heartbeat at
    /// least this often; the server marks an agent dead after a small
    /// multiple of missed intervals.
    pub heartbeat_interval_seconds: u32,
    /// CLOACINA-T-1083 — when the agent's key expires (RFC 3339). `None`: the
    /// key does not expire, or an older server. The agent logs it at start,
    /// and warns when the key is close to expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_expires_at: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────
// Heartbeat: POST /v1/agent/heartbeat
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHeartbeatRequest {
    pub protocol_version: u32,
    pub agent_id: String,
    /// Number of work packets currently in flight on this agent.
    pub in_flight: u32,
    /// Currently-available capacity (`max_concurrency - in_flight`). The
    /// `FleetExecutor` uses this for selection.
    pub available_capacity: u32,
    /// CLOACINA-T-1011 — the delivery-outbox ids of the pushes this agent has
    /// in work. The server renews the lease of those rows, so the delivery
    /// sweeper does not push a packet again while its agent still works on
    /// it. Empty (the serde default) ⇒ nothing in work, or an older agent.
    #[serde(default)]
    pub in_flight_push_ids: Vec<i64>,
    /// CLOACINA-T-1126 — the worker processes the agent started and retired
    /// since the last heartbeat the server took. `None` (the serde default)
    /// ⇒ nothing to count, or an older agent. An older server ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_counts: Option<AgentWorkerCounts>,
}

/// CLOACINA-T-1126 — counts of the agent's worker processes over one
/// heartbeat interval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWorkerCounts {
    /// Jobs that started a new worker process.
    #[serde(default)]
    pub cold_starts: u64,
    /// Jobs that ran in a warm worker: one that had run a job of the same
    /// package version and tenant before, with the package still loaded.
    #[serde(default)]
    pub warm_starts: u64,
    /// Warm workers retired, by reason (see [`WARM_RETIRE_REASONS`]).
    #[serde(default)]
    pub retired: std::collections::BTreeMap<String, u64>,
}

impl AgentWorkerCounts {
    /// True when there is nothing to send.
    pub fn is_empty(&self) -> bool {
        self.cold_starts == 0 && self.warm_starts == 0 && self.retired.values().all(|n| *n == 0)
    }

    /// Add `other` to these counts.
    pub fn add(&mut self, other: &AgentWorkerCounts) {
        self.cold_starts += other.cold_starts;
        self.warm_starts += other.warm_starts;
        for (reason, n) in &other.retired {
            *self.retired.entry(reason.clone()).or_default() += n;
        }
    }
}

/// CLOACINA-T-1126 — why an agent retires a warm worker. The server counts
/// a reason outside this list as `other`.
pub const WARM_RETIRE_REASONS: &[&str] = &[
    // Idle for longer than the agent's idle time.
    "idle",
    // Ran the most jobs a worker may run.
    "max_jobs",
    // Held more memory after a job than the agent allows a warm worker.
    "memory",
    // A job changed the environment or left a process running.
    "dirty",
    // The pool of idle workers was full; the oldest went.
    "pool_full",
    // The agent as a whole was short of memory.
    "pressure",
    // Found dead when a job wanted it.
    "dead",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHeartbeatResponse {
    pub protocol_version: u32,
    /// CLOACI-T-0861 / D-5 — the server's one-time-key-pool replenish signal:
    /// how many fresh [`EphemeralKeyEntry`]s it would like the agent to top up
    /// (because consumption has drawn the persisted pool below its low-water
    /// mark). `0` (the serde default, so pre-pool servers read as `0`) ⇒ the pool
    /// is healthy. The agent responds by POSTing an [`AgentKeyReplenishRequest`].
    #[serde(default)]
    pub replenish_keys: u32,
}

// ─────────────────────────────────────────────────────────────────────────
// Key-pool top-up: POST /v1/agent/keys (agent → server)
// ─────────────────────────────────────────────────────────────────────────

/// CLOACI-T-0861 / D-5 — the agent tops up its server-side one-time key pool.
///
/// Sent either in response to a [`AgentHeartbeatResponse::replenish_keys`] signal
/// or proactively when the agent's local pool drops below its own threshold. Each
/// carried [`EphemeralKeyEntry`] is a fresh one-time public key the server appends
/// to the agent's unused pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentKeyReplenishRequest {
    pub protocol_version: u32,
    pub agent_id: String,
    /// Fresh one-time public keys to append to the agent's server-side pool.
    pub keys: Vec<EphemeralKeyEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentKeyReplenishResponse {
    pub protocol_version: u32,
    /// How many keys the server accepted into the pool (0 if the agent was
    /// unknown / needs to re-register).
    pub accepted: u32,
}

// ─────────────────────────────────────────────────────────────────────────
// Work packet: substrate Push payload (server → agent over WS)
// ─────────────────────────────────────────────────────────────────────────

/// Fully self-contained work packet — everything a DB-less agent needs to
/// run one task without ever touching the database.
///
/// Serialized as JSON into the substrate `Push.payload_b64`. On Postgres the
/// outbox row that carries this is enqueued in the same transaction as the
/// state change that produced the work (by the `FleetExecutor`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkPacket {
    pub protocol_version: u32,
    pub task_execution_id: String,
    pub workflow_execution_id: String,
    pub task_name: String,
    pub attempt: i32,
    /// Merged dependency context the task closure consumes — eagerly
    /// resolved by the server because the agent has no DAL. (For very large
    /// contexts a future variant may swap inline JSON for a context-fetch
    /// REST reference; OQ-1.)
    pub context: serde_json::Value,
    /// Pointer to the cdylib artifact the agent must `dlopen`.
    pub artifact: ArtifactRef,
    /// Per-task execution timeout.
    pub timeout_seconds: u32,
    /// Tenant scope. The agent's authenticated context must match this to
    /// even receive the packet; included here so the agent can pass it into
    /// the runtime when constructing the task's execution scope.
    pub tenant_id: Option<String>,
    /// Package language, so the agent loads it the right way: `"rust"` (or
    /// absent, for older servers) → `dlopen` the cdylib at `artifact`;
    /// `"python"` → fetch the source archive and import it via PyO3. Defaults
    /// to `"rust"` when missing so a packet from a pre-CLOACI-T-0716 server is
    /// still handled as before. (CLOACI-T-0716)
    #[serde(default)]
    pub language: Option<String>,
    /// CLOACI-T-0861 — secrets this task needs, each HPKE-wrapped to the target
    /// agent's advertised ephemeral public key. ONLY ciphertext crosses the wire
    /// (NFR-001/NFR-003); the agent unwraps with its ephemeral private key into
    /// the in-memory `Secrets` accessor. Empty/absent ⇒ no secrets for this task.
    #[serde(default)]
    pub wrapped_secrets: Vec<WrappedSecret>,
    /// CLOACI-T-0861 / D-5 — which pooled one-time key the `wrapped_secrets` are
    /// wrapped to (the [`EphemeralKeyEntry::key_id`] the server consumed for this
    /// dispatch). The agent looks up the matching private key, unwraps ONCE, and
    /// discards it (one-time use). `None` ⇒ no secrets / pre-pool wrap. ALL
    /// secrets in one dispatch wrap to the SAME key (this execution's key).
    #[serde(default)]
    pub secret_key_id: Option<String>,
    /// CLOACINA-T-1011 — names this one dispatch of the task. The agent echoes
    /// it in [`AgentResultRequest::dispatch_id`], and the server accepts a
    /// report only for the dispatch it waits on. So a report for an older
    /// dispatch of the same task cannot resolve a newer wait. `None` ⇒ a
    /// server from before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    /// CLOACINA-T-1027 — the agent pool the task was placed in. `None` ⇒ the
    /// pool `default`, or a server from before pools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// CLOACINA-T-1027 — the task's CPU request in millicores. `None` ⇒ the
    /// task declares none. The server used it to place the task; the agent
    /// does not cap the task's CPU by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millis: Option<u64>,
    /// CLOACINA-T-1027 — the task's memory request in bytes. `None` ⇒ the
    /// task declares none. The server places the task by it, and the agent
    /// stops a task that uses more (CLOACINA-T-1028). With `None` the agent
    /// uses the task's share of the agent as the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// CLOACINA-T-1027 — the task is marked `inline = true`: the agent runs
    /// it in its own process, with no worker process, no memory limit and no
    /// kill (CLOACINA-T-1028). `false` (and a server from before the field)
    /// ⇒ the agent runs the task in a worker process.
    #[serde(default)]
    pub inline: bool,
    /// CLOACINA-T-1091 — how many bytes of the end of the attempt's output
    /// the agent keeps and sends with the result (the server's
    /// `--task-output-max-bytes`). `None` ⇒ a server from before the field:
    /// the agent keeps [`DEFAULT_TASK_OUTPUT_MAX_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_max_bytes: Option<u64>,
}

/// CLOACINA-T-1091 — the bytes of the end of an attempt's output that the
/// agent keeps and the server stores, by default: 256 KiB.
pub const DEFAULT_TASK_OUTPUT_MAX_BYTES: u64 = 256 * 1024;

/// CLOACINA-T-1091 — the end of what one attempt wrote on stdout and stderr,
/// as one stream. Sent with the result, outside the outcome. It is task data:
/// no log line holds it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptOutput {
    /// The last bytes of the stream, as UTF-8 (a byte that is not UTF-8 is
    /// replaced by U+FFFD). The exact values of the attempt's own secrets are
    /// replaced by `***` when the agent masks them.
    pub text: String,
    /// How many bytes the attempt wrote in all.
    pub total_bytes: u64,
    /// `true` when `text` is not the whole stream: its start was cut.
    pub cut: bool,
}

impl std::fmt::Debug for AttemptOutput {
    /// The sizes only: the text is task data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptOutput")
            .field("text_bytes", &self.text.len())
            .field("total_bytes", &self.total_bytes)
            .field("cut", &self.cut)
            .finish()
    }
}

impl AttemptOutput {
    /// Keep at most the last `max_bytes` bytes of `text`, cut at a character
    /// boundary, and replace NUL characters, which a Postgres text column does
    /// not hold. Sets `cut` when bytes were dropped.
    pub fn capped(mut self, max_bytes: u64) -> Self {
        if self.text.contains('\0') {
            self.text = self.text.replace('\0', "\u{FFFD}");
        }
        let max = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        if self.text.len() > max {
            let mut start = self.text.len() - max;
            while !self.text.is_char_boundary(start) {
                start += 1;
            }
            self.text = self.text[start..].to_string();
            self.cut = true;
        }
        let kept = self.text.len() as u64;
        if self.total_bytes < kept {
            self.total_bytes = kept;
        }
        self
    }
}

/// CLOACINA-T-1028 — the server gave up on one dispatch (its wait for the
/// report ended) and asks the agent to stop the work. Serialized as JSON into
/// a substrate push of kind [`CANCEL_PACKET_KIND`].
///
/// The agent kills the worker process of `dispatch_id`, sends no report and
/// acks the push. A cancel for a dispatch it does not run is acked and
/// remembered, so the packet is not started if it arrives later. A task
/// marked `inline` has no worker and is not stopped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CancelPacket {
    pub protocol_version: u32,
    /// The task the dispatch belongs to, for the agent's log.
    pub task_execution_id: String,
    /// The dispatch to stop: [`WorkPacket::dispatch_id`].
    pub dispatch_id: String,
    /// Why the server gave up, in a few words, for the agent's log.
    #[serde(default)]
    pub reason: String,
}

/// One at-rest secret resolved by the server and HPKE-wrapped to a single
/// agent's ephemeral public key for one dispatch (CLOACI-T-0861).
///
/// The plaintext field-map is serialized to JSON then sealed; only `enc_b64`
/// (the HPKE encapsulated key) and `ciphertext_b64` (the AEAD ciphertext) travel
/// on the wire. The wrap is bound via AEAD associated data to the execution id +
/// secret name (see `security::fleet_secret::secret_aad`), so a captured blob
/// cannot be replayed against a different execution or secret even to the same
/// agent key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WrappedSecret {
    /// The secret name (the lookup key the task resolves via `ctx.secret(name)`).
    /// A NAME only — never a value.
    pub name: String,
    /// HPKE encapsulated key, base64 (standard).
    pub enc_b64: String,
    /// HPKE AEAD ciphertext of the JSON `{field: value}` map, base64 (standard).
    pub ciphertext_b64: String,
}

/// One reactor firing shipped to an agent for whole-graph execution
/// (CLOACI-T-0722). The server pre-converts the reactor's `InputCache`
/// snapshot into the FFI cache shape (source name → JSON string), so the
/// agent's job is: fetch the cdylib by digest, `execute_graph(cache)`,
/// report the outcome via the standard `/v1/agent/result` rendezvous keyed
/// by `firing_id`. Accumulators + reactor state never leave the server —
/// only the compute does.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphWorkPacket {
    pub protocol_version: u32,
    /// Rendezvous key: a fresh UUID per firing. The agent reports it back as
    /// the `task_execution_id` of its `AgentResultRequest` (the coordinator
    /// is a plain uuid→result rendezvous; graph firings reuse it).
    pub firing_id: String,
    /// The graph (== reactor) name inside the package.
    pub graph_name: String,
    /// The firing's input snapshot in FFI shape: source name → UTF-8 JSON.
    pub cache: std::collections::HashMap<String, String>,
    /// Pointer to the cdylib artifact the agent must `dlopen`.
    pub artifact: ArtifactRef,
    /// Per-firing execution timeout.
    pub timeout_seconds: u32,
    /// Tenant scope (same semantics as [`WorkPacket::tenant_id`]).
    pub tenant_id: Option<String>,
    /// Package language (CLOACI-T-0841): `"rust"`/absent → dlopen the cdylib
    /// and FFI `execute_graph`; `"python"` → fetch the SOURCE archive, import
    /// it (registering the graph executors), and execute via the Python
    /// graph executor. Mirrors [`WorkPacket::language`].
    #[serde(default)]
    pub language: Option<String>,
    /// CLOACI-T-0861 — secrets the graph needs, HPKE-wrapped to the agent's
    /// ephemeral public key. Same semantics as [`WorkPacket::wrapped_secrets`];
    /// the AAD binds each blob to `firing_id` + secret name.
    #[serde(default)]
    pub wrapped_secrets: Vec<WrappedSecret>,
    /// CLOACI-T-0861 / D-5 — which pooled one-time key the `wrapped_secrets` are
    /// wrapped to. Same semantics as [`WorkPacket::secret_key_id`]; AAD uses
    /// `firing_id` as the execution id.
    #[serde(default)]
    pub secret_key_id: Option<String>,
    /// CLOACINA-T-1125 — run the firing in the agent process, with no worker
    /// process, no memory limit and no kill. `false` (and a server from
    /// before the field) ⇒ the agent runs the firing in a worker process.
    /// The server sets it from `--fleet-graph-firings` (default `inline`).
    #[serde(default)]
    pub inline: bool,
}

/// Reference to a workflow artifact (cdylib) the agent must fetch + load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    /// Content-addressed digest. Matches `workflow_packages.content_hash`.
    pub digest: String,
    /// REST URL the agent fetches from (relative or absolute). Typically
    /// `/v1/agent/artifact/{digest}` on the server.
    pub fetch_url: String,
    /// Target triple the cdylib was built for (OQ-6 fail-closed). The agent
    /// MUST compare to its own `target_triple` and refuse on mismatch rather
    /// than attempt `dlopen`.
    pub build_target_triple: String,
}

// ─────────────────────────────────────────────────────────────────────────
// Result report: POST /v1/agent/result
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResultRequest {
    pub protocol_version: u32,
    pub agent_id: String,
    pub task_execution_id: String,
    /// Echoed from the original work packet so the server can reject stale
    /// reports (an agent reporting attempt N on a row already retried to N+1).
    pub attempt: i32,
    /// CLOACINA-T-1011 — echoed from [`WorkPacket::dispatch_id`]. `None` ⇒ an
    /// agent from before this field, or a graph firing (keyed by firing id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    pub duration_ms: u64,
    pub outcome: AgentOutcome,
    /// CLOACINA-T-1091 — the end of the attempt's output, outside the
    /// outcome. `None` ⇒ the attempt ran with no worker process (`inline`),
    /// a graph firing or a poll, or an agent from before the field. A server
    /// from before the field ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<AttemptOutput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResultResponse {
    pub protocol_version: u32,
}

// ─────────────────────────────────────────────────────────────────────────
// Undecodable packet: POST /v1/agent/undecodable
// ─────────────────────────────────────────────────────────────────────────

/// CLOACINA-T-1058 — the agent got a push that it cannot decode into a
/// [`WorkPacket`] or a [`GraphWorkPacket`], so it has no task id to report
/// with. It names the push by its delivery-outbox id; the server reads its
/// own row to find the task or the firing, and ends the wait with a failure.
///
/// A server from before this route answers 404. The agent then acks the
/// push, and the task waits out its time limit as it did before.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentUndecodableRequest {
    pub protocol_version: u32,
    pub agent_id: String,
    /// The `id` of the push frame: the delivery-outbox row of the packet.
    pub push_id: i64,
    /// Why the decode failed, in the agent's words.
    pub error: String,
    /// The version of the agent binary, for the error the task ends with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentUndecodableResponse {
    pub protocol_version: u32,
}

/// Outcome of one work packet as reported by the agent. The server's
/// `FleetExecutor` reconciliation maps these onto the shared
/// `crate::executor::TaskResultHandler::handle_outcome` Result variant,
/// guaranteeing the thread and fleet executors agree on status / retry /
/// context-persist semantics.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentOutcome {
    /// Task closure returned successfully with a produced output context.
    Success { context: serde_json::Value },
    /// Task closure returned an error.
    Failure {
        message: String,
        classification: FailureClassification,
        /// CLOACINA-T-1354 — how the server retries the task, when the task
        /// said (a provider member's `RetryHint`). `None` ⇒ the task's retry
        /// policy alone decides, or an agent from before the field. A server
        /// from before the field ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_hint: Option<RetryHint>,
    },
    /// Agent refused to run the work packet (pre-execution). Server should
    /// treat as transient and reschedule onto a different agent.
    Refused {
        reason: RefusalReason,
        message: String,
    },
}

/// Bounded classification of a task-level failure so the server's retry
/// decision is consistent with what `TaskResultHandler::is_transient_error`
/// would have decided locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClassification {
    /// Task code returned an error (analog of `ExecutorError::TaskExecution`).
    /// Retried only if the task's `RetryPolicy` says so.
    TaskError,
    /// Timeout, network, or other clearly-transient failure — preferred for retry.
    Transient,
    /// Invalid input / context / configuration. No retry.
    Validation,
    /// Task ran past its `timeout_seconds`.
    Timeout,
}

/// Why the agent refused to even run the packet. Treated as transient by the
/// server (reschedule to a different agent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// `agent.target_triple != artifact.build_target_triple` (OQ-6 fail-closed).
    TargetTripleMismatch,
    /// Artifact REST fetch failed (server unreachable, 404, 5xx, IO error).
    ArtifactFetchFailed,
    /// `dlopen` / runtime load failed (corrupted cdylib, missing symbol).
    RuntimeLoadFailed,
    /// Agent is draining or shutting down.
    Shutdown,
    /// Server tried to route a packet whose tenant the agent isn't authorized for.
    TenantMismatch,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_packet_round_trips_as_json() {
        let p = WorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "t1".into(),
            workflow_execution_id: "w1".into(),
            task_name: "ns::task".into(),
            attempt: 1,
            context: serde_json::json!({"k": 42}),
            artifact: ArtifactRef {
                digest: "deadbeef".into(),
                fetch_url: "/v1/agent/artifact/deadbeef".into(),
                build_target_triple: "aarch64-apple-darwin".into(),
            },
            timeout_seconds: 60,
            tenant_id: Some("t1".into()),
            language: Some("rust".into()),
            wrapped_secrets: Vec::new(),
            secret_key_id: None,
            dispatch_id: None,
            pool: Some("large".into()),
            cpu_millis: Some(4000),
            memory_bytes: Some(32 << 30),
            inline: true,
            output_max_bytes: Some(1024),
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: WorkPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(back.output_max_bytes, Some(1024));
        // CLOACINA-T-1027: the pool, the requests and the inline mark.
        assert_eq!(back.pool.as_deref(), Some("large"));
        assert_eq!(back.cpu_millis, Some(4000));
        assert_eq!(back.memory_bytes, Some(32 << 30));
        assert!(back.inline);
        assert_eq!(back.task_execution_id, "t1");
        assert_eq!(back.artifact.build_target_triple, "aarch64-apple-darwin");
        assert_eq!(back.context, serde_json::json!({"k": 42}));
    }

    /// CLOACINA-T-1091: the cap keeps the end, at a character boundary, and
    /// a NUL is replaced.
    #[test]
    fn attempt_output_capped_keeps_the_end() {
        let out = AttemptOutput {
            text: "abcdef".into(),
            total_bytes: 6,
            cut: false,
        }
        .capped(4);
        assert_eq!(out.text, "cdef");
        assert!(out.cut);
        assert_eq!(out.total_bytes, 6);

        // "é" is two bytes: a cut in its middle moves past it.
        let out = AttemptOutput {
            text: "aéb".into(),
            total_bytes: 4,
            cut: false,
        }
        .capped(2);
        assert_eq!(out.text, "b");
        assert!(out.cut);

        let out = AttemptOutput {
            text: "a\0b".into(),
            total_bytes: 3,
            cut: false,
        }
        .capped(1024);
        assert_eq!(out.text, "a\u{FFFD}b");
        assert!(!out.cut);
    }

    /// CLOACINA-T-1091: the output is outside the outcome, a report with
    /// none has no field, and the debug form holds no text.
    #[test]
    fn result_output_is_optional_and_its_debug_holds_no_text() {
        let legacy = r#"{"protocol_version":1,"agent_id":"a","task_execution_id":"t",
            "attempt":1,"duration_ms":5,"outcome":{"kind":"failure","message":"m",
            "classification":"task_error"}}"#;
        let back: AgentResultRequest = serde_json::from_str(legacy).unwrap();
        assert!(back.output.is_none());
        let json = serde_json::to_value(&back).unwrap();
        assert!(json.get("output").is_none(), "{json}");

        let out = AttemptOutput {
            text: "the secret line".into(),
            total_bytes: 15,
            cut: false,
        };
        assert!(!format!("{out:?}").contains("secret"));
    }

    #[test]
    fn register_request_advertises_a_key_pool() {
        // D-5: a modern agent advertises a pool; serde(default) keeps a pre-pool
        // agent's payload (no `ephemeral_key_pool`) decodable as an empty pool.
        let pool = vec![
            EphemeralKeyEntry {
                key_id: "k1".into(),
                public_key_b64: "AAAA".into(),
            },
            EphemeralKeyEntry {
                key_id: "k2".into(),
                public_key_b64: "BBBB".into(),
            },
        ];
        let req = AgentRegisterRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id: Some("a1".into()),
            max_concurrency: 4,
            target_triple: "aarch64-apple-darwin".into(),
            capabilities: vec![],
            ephemeral_public_key: None,
            ephemeral_key_pool: pool.clone(),
            cpu_millis: Some(4000),
            memory_bytes: Some(32 << 30),
            agent_version: Some("0.13.0".into()),
            plugin_interface_version: Some(PLUGIN_INTERFACE_VERSION),
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: AgentRegisterRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ephemeral_key_pool, pool);
        // CLOACINA-T-1027: the agent's totals.
        assert_eq!(back.cpu_millis, Some(4000));
        assert_eq!(back.memory_bytes, Some(32 << 30));
        // CLOACINA-T-1086: the agent's versions.
        assert_eq!(back.agent_version.as_deref(), Some("0.13.0"));
        assert_eq!(
            back.plugin_interface_version,
            Some(PLUGIN_INTERFACE_VERSION)
        );

        // Pre-pool payload: no `ephemeral_key_pool` field → empty pool.
        let legacy = r#"{"protocol_version":1,"max_concurrency":4,"target_triple":"x"}"#;
        let back: AgentRegisterRequest = serde_json::from_str(legacy).unwrap();
        assert!(back.ephemeral_key_pool.is_empty());
        // CLOACINA-T-1027: an agent from before the totals reports none.
        assert_eq!(back.cpu_millis, None);
        assert_eq!(back.memory_bytes, None);
        // CLOACINA-T-1086: and no versions: it counts as 0.12.
        assert_eq!(back.agent_version, None);
        assert_eq!(back.plugin_interface_version, None);
    }

    #[test]
    fn work_packet_secret_key_id_round_trips() {
        let p = WorkPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "t1".into(),
            workflow_execution_id: "w1".into(),
            task_name: "ns::task".into(),
            attempt: 1,
            context: serde_json::json!({}),
            artifact: ArtifactRef {
                digest: "d".into(),
                fetch_url: "/x".into(),
                build_target_triple: "aarch64-apple-darwin".into(),
            },
            timeout_seconds: 60,
            tenant_id: None,
            language: None,
            wrapped_secrets: Vec::new(),
            secret_key_id: Some("key-42".into()),
            dispatch_id: None,
            pool: None,
            cpu_millis: None,
            memory_bytes: None,
            inline: false,
            output_max_bytes: None,
        };
        // CLOACINA-T-1027: a task that declares nothing adds nothing to the
        // packet but `inline`, and a packet from an older server (none of the
        // fields) reads as "default pool, no request, not inline".
        let value = serde_json::to_value(&p).unwrap();
        assert!(value.get("pool").is_none());
        assert!(value.get("cpu_millis").is_none());
        assert!(value.get("memory_bytes").is_none());
        let mut older = value.clone();
        older.as_object_mut().unwrap().remove("inline");
        let from_older: WorkPacket = serde_json::from_value(older).unwrap();
        assert_eq!(from_older.pool, None);
        assert_eq!(from_older.memory_bytes, None);
        assert!(!from_older.inline);
        let json = serde_json::to_string(&p).unwrap();
        let back: WorkPacket = serde_json::from_str(&json).unwrap();
        assert_eq!(back.secret_key_id.as_deref(), Some("key-42"));
    }

    #[test]
    fn outcome_variants_round_trip_with_snake_case_tags() {
        let success = AgentOutcome::Success {
            context: serde_json::json!({}),
        };
        let json = serde_json::to_string(&success).unwrap();
        assert!(json.contains("\"kind\":\"success\""));
        let back: AgentOutcome = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AgentOutcome::Success { .. }));

        let failure = AgentOutcome::Failure {
            message: "oops".into(),
            classification: FailureClassification::Transient,
            retry_hint: None,
        };
        let json = serde_json::to_string(&failure).unwrap();
        assert!(json.contains("\"kind\":\"failure\""));
        assert!(json.contains("\"classification\":\"transient\""));
        let back: AgentOutcome = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            AgentOutcome::Failure {
                classification: FailureClassification::Transient,
                ..
            }
        ));

        let refused = AgentOutcome::Refused {
            reason: RefusalReason::TargetTripleMismatch,
            message: "expected x86_64, got aarch64".into(),
        };
        let json = serde_json::to_string(&refused).unwrap();
        assert!(json.contains("\"reason\":\"target_triple_mismatch\""));
        let back: AgentOutcome = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            AgentOutcome::Refused {
                reason: RefusalReason::TargetTripleMismatch,
                ..
            }
        ));
    }

    /// CLOACINA-T-1354: the retry hint of a failure is optional on the wire.
    /// An old agent's report (no field) decodes as no hint; an old server,
    /// whose `Failure` has no such field, still decodes a new agent's report.
    #[test]
    fn the_retry_hint_of_a_failure_crosses_old_and_new() {
        let old_agent = r#"{"kind":"failure","message":"boom","classification":"task_error"}"#;
        let AgentOutcome::Failure { retry_hint, .. } =
            serde_json::from_str::<AgentOutcome>(old_agent).unwrap()
        else {
            panic!("a failure");
        };
        assert_eq!(retry_hint, None);

        let plain = AgentOutcome::Failure {
            message: "boom".into(),
            classification: FailureClassification::TaskError,
            retry_hint: None,
        };
        assert!(
            !serde_json::to_string(&plain)
                .unwrap()
                .contains("retry_hint")
        );

        let hinted = AgentOutcome::Failure {
            message: "HTTP 429".into(),
            classification: FailureClassification::TaskError,
            retry_hint: Some(RetryHint::After { secs: 30 }),
        };
        let json = serde_json::to_string(&hinted).unwrap();
        assert!(
            json.contains(r#""retry_hint":{"kind":"after","secs":30}"#),
            "{json}"
        );
        let AgentOutcome::Failure { retry_hint, .. } =
            serde_json::from_str::<AgentOutcome>(&json).unwrap()
        else {
            panic!("a failure");
        };
        assert_eq!(retry_hint, Some(RetryHint::After { secs: 30 }));

        /// `AgentOutcome` of a server from before the field.
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum OldAgentOutcome {
            Failure {
                message: String,
                classification: FailureClassification,
            },
        }
        let OldAgentOutcome::Failure {
            message,
            classification,
        } = serde_json::from_str(&json).unwrap();
        assert_eq!(message, "HTTP 429");
        assert_eq!(classification, FailureClassification::TaskError);
    }

    /// CLOACINA-T-1028: the cancel message, and a payload with no reason.
    #[test]
    fn cancel_packet_round_trips_and_the_reason_is_optional() {
        let p = CancelPacket {
            protocol_version: AGENT_PROTOCOL_VERSION,
            task_execution_id: "t1".into(),
            dispatch_id: "d1".into(),
            reason: "the result wait ended".into(),
        };
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<CancelPacket>(&json).unwrap(), p);
        let bare = r#"{"protocol_version":1,"task_execution_id":"t1","dispatch_id":"d1"}"#;
        let back: CancelPacket = serde_json::from_str(bare).unwrap();
        assert_eq!(back.dispatch_id, "d1");
        assert_eq!(back.reason, "");
        assert_ne!(CANCEL_PACKET_KIND, WORK_PACKET_KIND);
        assert_ne!(CANCEL_PACKET_KIND, GRAPH_PACKET_KIND);
    }

    /// CLOACINA-T-1125: a graph packet from a server before `inline` runs
    /// in a worker; the field rides the wire when set.
    #[test]
    fn a_graph_packet_with_no_inline_field_is_not_inline() {
        let older = r#"{"protocol_version":1,"firing_id":"f1","graph_name":"g","cache":{},
            "artifact":{"digest":"d","fetch_url":"/v1/agent/artifact/d","build_target_triple":"t"},
            "timeout_seconds":60,"tenant_id":null}"#;
        let mut p: GraphWorkPacket = serde_json::from_str(older).unwrap();
        assert!(!p.inline);
        p.inline = true;
        let back: GraphWorkPacket =
            serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(back.inline);
    }

    #[test]
    fn a_heartbeat_carries_worker_counts_only_when_it_has_some() {
        let older = r#"{"protocol_version":1,"agent_id":"a","in_flight":0,"available_capacity":4}"#;
        let mut hb: AgentHeartbeatRequest = serde_json::from_str(older).unwrap();
        assert_eq!(hb.worker_counts, None);
        assert!(
            !serde_json::to_string(&hb)
                .unwrap()
                .contains("worker_counts")
        );
        let mut counts = AgentWorkerCounts {
            cold_starts: 2,
            warm_starts: 5,
            ..Default::default()
        };
        counts.retired.insert("idle".into(), 1);
        let mut more = counts.clone();
        more.add(&counts);
        assert_eq!(more.warm_starts, 10);
        assert_eq!(more.retired["idle"], 2);
        assert!(AgentWorkerCounts::default().is_empty());
        hb.worker_counts = Some(counts.clone());
        let back: AgentHeartbeatRequest =
            serde_json::from_str(&serde_json::to_string(&hb).unwrap()).unwrap();
        assert_eq!(back.worker_counts, Some(counts));
    }

    #[test]
    fn agent_recipient_prefix_is_stable() {
        // T-0633's FleetExecutor + the agent both depend on this constant.
        assert_eq!(AGENT_RECIPIENT_PREFIX, "agent:");
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, "abc-123");
        assert_eq!(recipient, "agent:abc-123");
    }

    #[test]
    fn register_request_agent_id_defaults_to_none() {
        let json = r#"{"protocol_version":1,"max_concurrency":4,"target_triple":"x86_64-unknown-linux-gnu"}"#;
        let req: AgentRegisterRequest = serde_json::from_str(json).unwrap();
        assert!(req.agent_id.is_none());
        assert!(req.capabilities.is_empty());
    }
}
