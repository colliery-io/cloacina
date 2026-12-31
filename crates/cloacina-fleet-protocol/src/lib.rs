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

//! The wire types of the fleet protocol between the server and its agents
//! (CLOACINA-T-0631).
//!
//! `cloacina-server`, `cloacina-agent` and the `cloacina` engine use these
//! types. The crate holds serde types only (CLOACINA-T-1448).
//!
//! ## The two directions
//!
//! - **Server to agent**: the messages use the substrate (CLOACINA-D-0012 / CLOACINA-T-0626 /
//!   CLOACINA-T-0627). A `cloacina::delivery::ServerMessage::Push` with
//!   `kind == WORK_PACKET_KIND` holds a [`WorkPacket`] as JSON. An agent connects
//!   to `/v1/ws/delivery/{AGENT_RECIPIENT_PREFIX}{agent_id}` to get its packets.
//!   It acks each packet with the substrate `ClientMessage::Ack`.
//! - **Agent to server**: REST POSTs ([`AgentRegisterRequest`],
//!   [`AgentHeartbeatRequest`], [`AgentResultRequest`]). The substrate envelope
//!   is narrow on purpose. Fleet frames in its `ClientMessage` would tie the
//!   general substrate to the fleet.
//!
//! ## Idempotency and at-least-once delivery
//!
//! These come from the substrate. An agent must accept the same [`WorkPacket`]
//! more than once, for example after a new connection or after the sweeper
//! sends it again. The `FleetExecutor` of the server makes the result reports
//! idempotent with the shared `cloacina::executor::TaskResultHandler` (CLOACINA-T-0630).
//!
//! ## OQ-6: the target triple check
//!
//! Each [`ArtifactRef`] holds the `build_target_triple` of the cdylib. Each
//! [`AgentRegisterRequest`] holds the `target_triple` of the agent. On a
//! mismatch for a Rust package, the agent returns [`AgentOutcome::Refused`]
//! with [`RefusalReason::TargetTripleMismatch`]. It does not try a `dlopen` for
//! a different target, which can crash with no clear cause. This check makes
//! a wrong configuration easy to see.

// CLOACINA-T-1585: CI fails on a public item with no doc, and on a
// function that returns `Result` with no `# Errors` section.
#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

use cloacina_api_types::RetryHint;
use serde::{Deserialize, Serialize};

/// The version of the fleet wire protocol. It goes up at a change that older
/// peers cannot read. Each frame holds it, so that peers can agree on it or
/// refuse.
pub const AGENT_PROTOCOL_VERSION: u32 = 1;

/// The lowest agent protocol number that the server accepts (CLOACINA-T-1086).
/// The number changes only at a minor release. For one minor release, this
/// value stays at the number of the minor release before. Thus an agent of
/// the minor release before continues to work.
pub const MIN_AGENT_PROTOCOL_VERSION: u32 = 1;

/// The substrate envelope `kind` of a `ServerMessage::Push` that holds a
/// [`WorkPacket`]. The constant keeps the string out of the call sites.
pub const WORK_PACKET_KIND: &str = "agent_work";

/// The substrate push `kind` of a [`CancelPacket`] (CLOACINA-T-1028). The server
/// stopped its wait for a dispatch and asks the agent to stop its worker
/// process. An agent of an older release acks the push and ignores it.
pub const CANCEL_PACKET_KIND: &str = "agent_cancel";

/// The substrate recipient prefix of agent connections. The full recipient
/// string of an agent is `format!("{}{}", AGENT_RECIPIENT_PREFIX, agent_id)`.
pub const AGENT_RECIPIENT_PREFIX: &str = "agent:";

/// The default heartbeat interval that the server gives to an agent at
/// registration. The operator can set a different value.
pub const DEFAULT_HEARTBEAT_INTERVAL_SECONDS: u32 = 15;

/// The time that the server waits for the report of a task after the time
/// limit of the task (CLOACINA-T-1014). The clock of the agent starts after it
/// takes the packet and loads the package. Also, the report needs some time to
/// arrive.
pub const RESULT_WAIT_GRACE_SECONDS: u64 = 30;

/// The added time that the server waits for a report after the time limit and
/// the grace, while the agent still holds the packet (CLOACINA-T-1251). At the
/// end of the grace, the server sends the cancel, which stops a running task.
/// Thus a packet that the agent still holds is a finished result. The agent
/// cannot deliver it yet, because the server or its database is not available.
/// The agent keeps the result and tries again until this window also ends.
pub const LATE_REPORT_WINDOW_SECONDS: u64 = 900;

/// The target triple of the host, as near as the code can find it. Version 1
/// uses `<arch>-<os>` from `std::env::consts`. Thus it does not separate glibc
/// from musl, for example.
///
/// The agent uses it for its own `target_triple` and
/// for the OQ-6 comparison. The server uses it as the build triple of a package
/// that records none. Thus the OQ-6 check compares exact strings. Full target
/// triples can come later.
pub fn host_target_triple() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

// ─────────────────────────────────────────────────────────────────────────
// Registration: POST /v1/agent/register
// ─────────────────────────────────────────────────────────────────────────

/// The body of `POST /v1/agent/register`: an agent tells the server its
/// capacity, its target and its keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRegisterRequest {
    /// The fleet protocol version of the agent, `AGENT_PROTOCOL_VERSION` of its
    /// release.
    /// The server refuses a value outside
    /// `MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// An agent id that the caller chooses (for example, a hash of the host name
    /// and the pid). If `None`, the server gives a new id and returns it in
    /// [`AgentRegisterResponse::agent_id`].
    #[serde(default)]
    pub agent_id: Option<String>,
    /// The maximum number of tasks that this agent runs at the same time.
    pub max_concurrency: u32,
    /// The target triple of the agent host (for example, `aarch64-apple-darwin`).
    /// OQ-6: the `FleetExecutor` assigns only work whose
    /// `ArtifactRef::build_target_triple` is the same.
    pub target_triple: String,
    /// Free capability tags that the `FleetExecutor` can use to route work
    /// (for example, `gpu`, `large_memory`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// CLOACINA-T-0861 (replaced by `ephemeral_key_pool`): one ephemeral X25519
    /// **public** key (standard base64). The field stays for an agent of a
    /// release before the pool. When the pool is empty, the server makes one
    /// pool entry from this key. A current agent sets `None` and sends
    /// `ephemeral_key_pool`. With `None` and an empty pool, the agent has no key.
    /// Then the server must not wrap secrets to it.
    #[serde(default)]
    pub ephemeral_public_key: Option<String>,

    /// CLOACINA-T-0861 / COLLIERY-I-0132 **D-5 (one-time key pool)**: a pool of one-time
    /// ephemeral X25519 public keys, each with a `key_id`. The server stores
    /// the pool for the agent. It CONSUMES exactly one entry for each dispatch
    /// that has secrets. It wraps the secrets of that execution to the key, and
    /// puts the `key_id` in [`WorkPacket::secret_key_id`]. The agent holds the
    /// paired private keys.
    ///
    /// When the packet comes, the agent unwraps ONCE with
    /// the matching key, then discards the key. Thus each execution gets forward
    /// secrecy over the push protocol, with no round trip for each dispatch.
    /// The agent adds keys with [`AgentKeyReplenishRequest`] when the server
    /// asks for them ([`AgentHeartbeatResponse::replenish_keys`]).
    #[serde(default)]
    pub ephemeral_key_pool: Vec<EphemeralKeyEntry>,

    /// CLOACINA-T-1027: the total CPU of the agent in millicores (`--cpu` /
    /// `CLOACINA_AGENT_CPU`). `None` means that the agent reports no value. Then
    /// the server places work on it by its slot count only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millis: Option<u64>,
    /// CLOACINA-T-1027: the memory that the agent gives to tasks, in bytes. It
    /// is `--memory` / `CLOACINA_AGENT_MEMORY` minus the share of the agent
    /// itself (`--reserved-memory`, CLOACINA-T-1028). `None` as for `cpu_millis`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,

    /// CLOACINA-T-1086: the release of the agent (`0.14.1`). The server accepts
    /// its own minor release and the one before. `None`: an agent of a release
    /// before the field, which counts as 0.12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// CLOACINA-T-1086: the plugin interface version of the Rust packages
    /// the agent loads (`cloacina::fleet::PLUGIN_INTERFACE_VERSION`). `None`: the agent gets
    /// no Rust package that has a recorded interface version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_interface_version: Option<u32>,
}

/// CLOACINA-T-0861 / D-5: one entry in the one-time ephemeral key pool of an agent.
///
/// The `key_id` is an opaque handle (a UUID) that the agent makes. The server
/// puts it on the dispatch that it wraps to that key. The agent uses it to find
/// the matching private key. `public_key_b64` is the serialized X25519 public
/// key (standard base64).
///
/// Each pool entry has one use AT MOST. The server
/// consumes it for one dispatch. The agent unwraps once and discards the
/// private key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EphemeralKeyEntry {
    /// The opaque one-time handle (a UUID that the agent makes).
    pub key_id: String,
    /// The serialized X25519 public key, in standard base64.
    pub public_key_b64: String,
}

/// The answer to `POST /v1/agent/register`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRegisterResponse {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id that the `FleetExecutor` uses for this agent. The agent MUST
    /// connect to the substrate WebSocket at
    /// `/v1/ws/delivery/{AGENT_RECIPIENT_PREFIX}{agent_id}`.
    pub agent_id: String,
    /// The heartbeat interval that the server asks for. The agent sends a
    /// heartbeat at this rate. The liveness sweep of the server uses the same
    /// interval to find agents that stopped.
    pub heartbeat_interval_seconds: u32,
    /// CLOACINA-T-1083: the time when the key of the agent expires (RFC 3339).
    /// `None`: the key does not expire, or the server is older. The agent logs
    /// it at the start, and gives a warning when the key is near its expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_expires_at: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────
// Heartbeat: POST /v1/agent/heartbeat
// ─────────────────────────────────────────────────────────────────────────

/// The body of `POST /v1/agent/heartbeat`. The agent sends it at the
/// interval of the register response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHeartbeatRequest {
    /// The fleet protocol version of the agent, `AGENT_PROTOCOL_VERSION` of its
    /// release.
    /// The server refuses a value outside
    /// `MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id of the agent, as the register response gave it.
    /// The server checks that the API key of the call holds this agent.
    pub agent_id: String,
    /// The number of work packets that this agent runs now.
    pub in_flight: u32,
    /// The capacity that is free now (`max_concurrency - in_flight`). The
    /// `FleetExecutor` uses it to select an agent.
    pub available_capacity: u32,
    /// CLOACINA-T-1011: the delivery outbox ids of the pushes that this agent
    /// works on. The server renews the lease of those rows. Thus the delivery
    /// sweeper does not push a packet again while its agent still works on it.
    /// Empty (the serde default): no work, or an older agent.
    #[serde(default)]
    pub in_flight_push_ids: Vec<i64>,
    /// CLOACINA-T-1126: the worker processes that the agent started and retired
    /// since the last heartbeat that the server took. `None` (the serde
    /// default): nothing to count, or an older agent. An older server ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_counts: Option<AgentWorkerCounts>,
}

/// CLOACINA-T-1126: the counts of the worker processes of the agent in one
/// heartbeat interval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWorkerCounts {
    /// The runs that started a new worker process.
    #[serde(default)]
    pub cold_starts: u64,
    /// The runs in a warm worker process. Such a process ran the same package
    /// version and tenant before, and it still has the package loaded.
    #[serde(default)]
    pub warm_starts: u64,
    /// The warm worker processes that the agent retired, by reason (see
    /// [`WARM_RETIRE_REASONS`]).
    #[serde(default)]
    pub retired: std::collections::BTreeMap<String, u64>,
}

impl AgentWorkerCounts {
    /// Returns true when there is nothing to send.
    pub fn is_empty(&self) -> bool {
        self.cold_starts == 0 && self.warm_starts == 0 && self.retired.values().all(|n| *n == 0)
    }

    /// Adds `other` to these counts.
    pub fn add(&mut self, other: &AgentWorkerCounts) {
        self.cold_starts += other.cold_starts;
        self.warm_starts += other.warm_starts;
        for (reason, n) in &other.retired {
            *self.retired.entry(reason.clone()).or_default() += n;
        }
    }
}

/// CLOACINA-T-1126: the reasons why an agent retires a warm worker process. The
/// server counts a reason that is not in this list as `other`.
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

/// The answer to `POST /v1/agent/heartbeat`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHeartbeatResponse {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// CLOACINA-T-0861 / D-5: the request of the server for more one-time keys.
    /// It is the number of new [`EphemeralKeyEntry`] values that the server asks
    /// the agent to add, because the stored pool is below its low mark. `0`
    /// means that the pool has sufficient keys. It is the serde default, so a
    /// server of a release before the pool reads as `0`. The agent answers with
    /// a POST of an [`AgentKeyReplenishRequest`].
    #[serde(default)]
    pub replenish_keys: u32,
    /// CLOACINA-T-1488: the API key of the agent is due for its rotation. The
    /// agent gets a new key with an [`AgentKeyRenewRequest`]. `false` is the
    /// serde default: the key is not due, or the server is older. An older
    /// agent ignores the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub renew_key: bool,
}

// ─────────────────────────────────────────────────────────────────────────
// Renewal of the API key: POST /v1/agent/key (agent → server)
// ─────────────────────────────────────────────────────────────────────────

/// The capability that an agent registers when it can renew its API key with
/// no restart (CLOACINA-T-1488). The Kubernetes actuator rolls the pods of an
/// agent that does not have it when the key is due.
pub const RENEW_KEY_CAPABILITY: &str = "key:renew";

/// The body of `POST /v1/agent/key` (CLOACINA-T-1488). The agent sends it when
/// the server asks with [`AgentHeartbeatResponse::renew_key`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentKeyRenewRequest {
    /// The fleet protocol version of the agent, `AGENT_PROTOCOL_VERSION` of its
    /// release.
    /// The server refuses a value outside
    /// `MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id of the agent, as the register response gave it.
    /// The server checks that the API key of the call holds this agent.
    pub agent_id: String,
}

/// The answer to `POST /v1/agent/key`.
#[derive(Clone, Serialize, Deserialize)]
pub struct AgentKeyRenewResponse {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The new key, in plaintext. The server stores only its hash. The old key
    /// stays valid until it expires or a revoke.
    pub api_key: String,
    /// The time when the new key expires (RFC 3339).
    pub key_expires_at: String,
}

impl std::fmt::Debug for AgentKeyRenewResponse {
    /// Leaves the key out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentKeyRenewResponse")
            .field("key_expires_at", &self.key_expires_at)
            .finish_non_exhaustive()
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Key-pool top-up: POST /v1/agent/keys (agent → server)
// ─────────────────────────────────────────────────────────────────────────

/// CLOACINA-T-0861 / D-5: the agent adds keys to its one-time key pool on the server.
///
/// The agent sends it when the server asks with
/// [`AgentHeartbeatResponse::replenish_keys`]. Each [`EphemeralKeyEntry`] in it
/// is a new one-time public key. The server adds it to the unused pool of the
/// agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentKeyReplenishRequest {
    /// The fleet protocol version of the agent, `AGENT_PROTOCOL_VERSION` of its
    /// release.
    /// The server refuses a value outside
    /// `MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id of the agent, as the register response gave it.
    /// The server checks that the API key of the call holds this agent.
    pub agent_id: String,
    /// The new one-time public keys to add to the pool of the agent on the server.
    pub keys: Vec<EphemeralKeyEntry>,
}

/// The answer to `POST /v1/agent/keys`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentKeyReplenishResponse {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The number of keys that the server added to the pool. It is 0 when the
    /// server does not know the agent, or the agent must register again.
    pub accepted: u32,
}

// ─────────────────────────────────────────────────────────────────────────
// Work packet: substrate Push payload (server → agent over WS)
// ─────────────────────────────────────────────────────────────────────────

/// A complete work packet. It holds all that an agent with no database needs
/// to run one task.
///
/// The packet goes as JSON into the substrate `Push.payload_b64`. The
/// `FleetExecutor` enqueues the outbox row that holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkPacket {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id of the task execution, a UUID as a string.
    /// The agent sends it back in `AgentResultRequest::task_execution_id`.
    pub task_execution_id: String,
    /// The id of the workflow execution of the task, a UUID as a string.
    pub workflow_execution_id: String,
    /// The full namespaced name of the task, for example
    /// `public::pkg::wf::task`.
    /// The agent parses the tenant and the task from it.
    pub task_name: String,
    /// The attempt number of the task execution.
    /// The agent sends it back in `AgentResultRequest::attempt`.
    pub attempt: i32,
    /// The merged dependency context that the task closure uses. The server
    /// resolves it before the dispatch, because the agent has no DAL. A later
    /// form can replace the inline JSON with a REST reference for very large
    /// contexts (OQ-1).
    pub context: serde_json::Value,
    /// The reference to the cdylib artifact that the agent must `dlopen`.
    pub artifact: ArtifactRef,
    /// The time limit of the task.
    pub timeout_seconds: u32,
    /// The tenant scope. The authenticated context of the agent must match it
    /// before the agent gets the packet. The packet holds it, so that the agent
    /// can give it to the runtime for the execution scope of the task.
    pub tenant_id: Option<String>,
    /// The language of the package, so that the agent loads it correctly
    /// (CLOACINA-T-0716). For `"rust"`, the agent opens the cdylib at `artifact`
    /// with `dlopen`. For `"python"`, the agent gets the source archive and
    /// imports it with PyO3. With no value, the agent uses `"rust"`. Thus a
    /// packet of a server before CLOACINA-T-0716 works as before.
    #[serde(default)]
    pub language: Option<String>,
    /// CLOACINA-T-0861: the secrets that this task needs. The server wraps each
    /// one with HPKE to an ephemeral public key of the target agent. ONLY
    /// ciphertext goes on the wire (NFR-001/NFR-003). The agent unwraps with its
    /// ephemeral private key into the in-memory `Secrets` accessor. Empty or
    /// absent: the task has no secrets.
    #[serde(default)]
    pub wrapped_secrets: Vec<WrappedSecret>,
    /// CLOACINA-T-0861 / D-5: the one-time pool key of `wrapped_secrets`. It is
    /// the [`EphemeralKeyEntry::key_id`] that the server consumed for this
    /// dispatch. The agent finds the matching private key, unwraps ONCE and
    /// discards the key. `None`: no secrets, or a wrap from before the pool.
    /// ALL secrets of one dispatch use the SAME key (the key of this execution).
    #[serde(default)]
    pub secret_key_id: Option<String>,
    /// CLOACINA-T-1518: the workflow secrets that the task gets, by name
    /// only. No value goes on the wire. The server puts a name here only
    /// after it checks the package of the task against the tenants file. The
    /// agent reads each one from its mounted files
    /// (`/var/run/cloacina/workflow-secrets/<name>/`) when it starts the
    /// task. It sends the values to the worker with the unwrapped secrets.
    ///
    /// An agent from before this field ignores it. The task then fails
    /// closed. The resolver of the agent refuses a name that is not a wrapped
    /// secret of the packet (`refusing_unsent`). Thus `ctx.secret(name)` gives
    /// "secret not granted" and never a value. The protocol number does not
    /// change: the field is additive, and no agent reads the number of a
    /// packet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflow_secret_refs: Vec<String>,
    /// CLOACINA-T-1011: the name of this one dispatch of the task. The agent
    /// sends it back in [`AgentResultRequest::dispatch_id`]. The server accepts
    /// a report only for the dispatch that it waits for. Thus a report for an
    /// older dispatch of the same task cannot end a newer wait. `None`: a server
    /// of a release before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    /// CLOACINA-T-1027: the agent pool where the server placed the task. `None`:
    /// the pool `default`, or a server of a release before pools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// CLOACINA-T-1027: the CPU request of the task in millicores. `None`: the
    /// task declares no request. The server uses it to place the task. The
    /// agent does not limit the CPU of the task with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millis: Option<u64>,
    /// CLOACINA-T-1027: the memory request of the task in bytes. `None`: the
    /// task declares no request. The server uses it to place the task. The
    /// agent stops a task that uses more (CLOACINA-T-1028). With `None`, the
    /// agent uses the share of the task in the agent as the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// CLOACINA-T-1027: the task has the mark `inline = true`. The agent runs
    /// it in its own process, with no worker process, no memory limit and no
    /// kill (CLOACINA-T-1028). With `false`, or a server of a release before
    /// the field, the agent runs the task in a worker process.
    #[serde(default)]
    pub inline: bool,
    /// CLOACINA-T-1091: the number of bytes at the end of the attempt output
    /// that the agent keeps and sends with the result. It is the
    /// `--task-output-max-bytes` setting of the server. `None`: a server of a
    /// release before the field. Then the agent keeps
    /// [`DEFAULT_TASK_OUTPUT_MAX_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_max_bytes: Option<u64>,
}

/// CLOACINA-T-1091: the default number of bytes at the end of the attempt
/// output that the agent keeps and the server stores: 256 KiB.
pub const DEFAULT_TASK_OUTPUT_MAX_BYTES: u64 = 256 * 1024;

/// CLOACINA-T-1091: the end of what one attempt wrote on stdout and stderr,
/// as one stream. The agent sends it with the result, outside the outcome. It
/// is task data, so no log line holds it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptOutput {
    /// The last bytes of the stream, as UTF-8. U+FFFD replaces each byte that is
    /// not UTF-8. When the agent masks the secrets of the attempt, `***`
    /// replaces their exact values.
    pub text: String,
    /// The total number of bytes that the attempt wrote.
    pub total_bytes: u64,
    /// `true` when `text` is not the full stream, because the agent cut its start.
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
    /// Keeps the last `max_bytes` bytes of `text` at most, and cuts at a
    /// character boundary. It also replaces NUL characters, because a
    /// PostgreSQL text column cannot hold them. It sets `cut` when it drops bytes.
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

/// CLOACINA-T-1028: the server stopped its wait for the report of one dispatch,
/// and asks the agent to stop the work. The server sends it as JSON in a
/// substrate push of kind [`CANCEL_PACKET_KIND`].
///
/// The agent kills the worker process of `dispatch_id`, sends no report and
/// acks the push. The agent also acks a cancel for a dispatch that it does not
/// run, and keeps it. Thus the agent does not start the packet if the packet
/// comes later. A task with the mark `inline` has no worker process, so the
/// agent does not stop it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CancelPacket {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The task of the dispatch, for the log of the agent.
    pub task_execution_id: String,
    /// The dispatch to stop: [`WorkPacket::dispatch_id`].
    pub dispatch_id: String,
    /// Why the server stopped its wait, in a few words, for the log of the agent.
    #[serde(default)]
    pub reason: String,
}

/// One secret at rest that the server resolved and wrapped with HPKE to the
/// ephemeral public key of one agent, for one dispatch (CLOACINA-T-0861).
///
/// The server serializes the plaintext field map to JSON, then seals it. Only
/// `enc_b64` (the HPKE encapsulated key) and `ciphertext_b64` (the AEAD
/// ciphertext) go on the wire. The AEAD associated data binds the wrap to the
/// execution id and the secret name (see `security::fleet_secret::secret_aad`).
/// Thus a captured blob does not open for a different execution or secret, even
/// with the same agent key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WrappedSecret {
    /// The name of the secret (the key that the task resolves with
    /// `ctx.secret(name)`). It is a NAME only, never a value.
    pub name: String,
    /// The HPKE encapsulated key, in standard base64.
    pub enc_b64: String,
    /// The HPKE AEAD ciphertext of the JSON `{field: value}` map, in standard base64.
    pub ciphertext_b64: String,
}

/// The reference to a workflow artifact (cdylib) that the agent must get and load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    /// The content digest. It is the same as `workflow_packages.content_hash`.
    pub digest: String,
    /// The REST URL where the agent gets the artifact (relative or absolute).
    /// Usually it is `/v1/agent/artifact/{digest}` on the server.
    pub fetch_url: String,
    /// The target triple of the cdylib build (OQ-6). The agent MUST compare it
    /// with its own `target_triple`. On a mismatch, the agent refuses and does
    /// not try `dlopen`.
    pub build_target_triple: String,
}

// ─────────────────────────────────────────────────────────────────────────
// Result report: POST /v1/agent/result
// ─────────────────────────────────────────────────────────────────────────

/// The body of `POST /v1/agent/result`: the outcome of one work packet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResultRequest {
    /// The fleet protocol version of the agent, `AGENT_PROTOCOL_VERSION` of its
    /// release.
    /// The server refuses a value outside
    /// `MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id of the agent, as the register response gave it.
    /// The server checks that the API key of the call holds this agent.
    pub agent_id: String,
    /// The value of `WorkPacket::task_execution_id`, sent back.
    /// The server refuses a value that is not a UUID.
    pub task_execution_id: String,
    /// The value of the work packet, sent back so that the server can refuse
    /// old reports. An example is a report of attempt N for a row that is at
    /// attempt N+1.
    pub attempt: i32,
    /// CLOACINA-T-1011: the value of [`WorkPacket::dispatch_id`], sent back.
    /// `None`: an agent of a release before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    /// The time in milliseconds that the agent took for the packet.
    /// It is 0 for a refusal.
    pub duration_ms: u64,
    /// What came of the packet: a success, a failure or a refusal.
    pub outcome: AgentOutcome,
    /// CLOACINA-T-1091: the end of the attempt output, outside the outcome.
    /// `None`: the attempt ran with no worker process (`inline`), a poll, or an
    /// agent of a release before the field. A server of a release before the
    /// field ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<AttemptOutput>,
}

/// The answer to `POST /v1/agent/result`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResultResponse {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
}

// ─────────────────────────────────────────────────────────────────────────
// Undecodable packet: POST /v1/agent/undecodable
// ─────────────────────────────────────────────────────────────────────────

/// CLOACINA-T-1058: the agent got a push that it cannot decode into a
/// [`WorkPacket`], so it has no task id for a report. It names the push by its
/// delivery outbox id. The server reads its own row to find the task or the
/// firing, and ends the wait with a failure.
///
/// A server of a release before this route answers 404. The agent then acks
/// the push, and the task waits until its time limit, as before.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentUndecodableRequest {
    /// The fleet protocol version of the agent, `AGENT_PROTOCOL_VERSION` of its
    /// release.
    /// The server refuses a value outside
    /// `MIN_AGENT_PROTOCOL_VERSION..=AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
    /// The id of the agent, as the register response gave it.
    /// The server checks that the API key of the call holds this agent.
    pub agent_id: String,
    /// The `id` of the push frame: the delivery outbox row of the packet.
    pub push_id: i64,
    /// Why the decode failed, in the words of the agent.
    pub error: String,
    /// The version of the agent binary, for the error the task ends with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
}

/// The answer to `POST /v1/agent/undecodable`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentUndecodableResponse {
    /// The fleet protocol version of the server: `AGENT_PROTOCOL_VERSION`.
    pub protocol_version: u32,
}

/// The outcome of one work packet, as the agent reports it. The `FleetExecutor`
/// of the server maps each outcome to a `Result` for the shared
/// `cloacina::executor::TaskResultHandler::handle_outcome`. Thus the thread
/// executor and the fleet executor use the same rules for status, retry and
/// the stored context.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentOutcome {
    /// The task closure returned an output context with no error.
    Success {
        /// The output context of the task, as JSON.
        /// The server turns it into the stored context of the task.
        context: serde_json::Value,
        /// CLOACINA-T-1723: the keys that the task removed from its context
        /// with the context API. A key that is only missing in `context` is
        /// not a removal. An agent of a release before the field sends
        /// nothing, and a server of a release before the field ignores it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed_keys: Vec<String>,
    },
    /// The task closure returned an error.
    Failure {
        /// The error message of the task closure.
        message: String,
        /// The class of the failure. The server maps `Timeout` to a task
        /// timeout.
        classification: FailureClassification,
        /// CLOACINA-T-1354: how the server retries the task, when the task
        /// gives a hint (the `RetryHint` of a provider member). `None`: only the
        /// retry policy of the task decides, or the agent is of a release before
        /// the field. A server of a release before the field ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_hint: Option<RetryHint>,
    },
    /// The agent did not run the work packet. See [`RefusalReason`] for how
    /// the server handles each reason.
    Refused {
        /// Why the agent did not run the packet.
        reason: RefusalReason,
        /// The detail of the refusal, in the words of the agent.
        /// The server puts it in the message of the task error.
        message: String,
    },
}

/// The class of a task failure. The server maps `Timeout` to a task timeout.
/// It maps each other class to a task error, with the class in the message.
/// Then `TaskResultHandler` and the retry policy of the task decide on a retry,
/// as for a local run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClassification {
    /// The task code returned an error (as `ExecutorError::TaskExecution`).
    TaskError,
    /// A timeout, a network error or a different transient failure.
    Transient,
    /// An input, context or configuration that is not valid.
    Validation,
    /// The task ran past its `timeout_seconds`.
    Timeout,
}

/// Why the agent did not run the packet. For `Shutdown`, the task waits for
/// capacity and uses no retry attempt. For `ArtifactFetchFailed`, the task
/// waits and the server dispatches it again, up to a time limit, with no retry
/// attempt. Each other reason, and a fetch refusal past the limit, is a failed
/// attempt. Then the retry policy of the task decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// `agent.target_triple != artifact.build_target_triple` (OQ-6 fail-closed).
    TargetTripleMismatch,
    /// The REST fetch of the artifact failed (no server, 404, 5xx, IO error).
    ArtifactFetchFailed,
    /// The `dlopen` or the runtime load failed (a damaged cdylib, a missing symbol).
    RuntimeLoadFailed,
    /// The agent is full, or it stops.
    Shutdown,
    /// The server sent a packet of a tenant that the agent has no access to.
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
            workflow_secret_refs: Vec::new(),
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

    /// CLOACINA-T-1518: the workflow secrets go by name; a packet with none
    /// has no field, and a packet from an older server reads as none.
    #[test]
    fn work_packet_workflow_secret_refs_are_names_only() {
        let mut p: WorkPacket = serde_json::from_value(serde_json::json!({
            "protocol_version": 1, "task_execution_id": "t", "workflow_execution_id": "w",
            "task_name": "a::p::wf::t", "attempt": 1, "context": {},
            "artifact": {"digest": "d", "fetch_url": "/x", "build_target_triple": "x"},
            "timeout_seconds": 60, "tenant_id": "a"
        }))
        .unwrap();
        assert!(p.workflow_secret_refs.is_empty());
        assert!(
            serde_json::to_value(&p)
                .unwrap()
                .get("workflow_secret_refs")
                .is_none()
        );
        p.workflow_secret_refs = vec!["orders-db".into()];
        let value = serde_json::to_value(&p).unwrap();
        assert_eq!(
            value["workflow_secret_refs"],
            serde_json::json!(["orders-db"])
        );
        let back: WorkPacket = serde_json::from_value(value).unwrap();
        assert_eq!(back.workflow_secret_refs, vec!["orders-db".to_string()]);
    }

    /// CLOACINA-T-1091: the cap keeps the end, at a character boundary, and
    /// replaces a NUL.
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
            plugin_interface_version: Some(9),
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: AgentRegisterRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ephemeral_key_pool, pool);
        // CLOACINA-T-1027: the agent's totals.
        assert_eq!(back.cpu_millis, Some(4000));
        assert_eq!(back.memory_bytes, Some(32 << 30));
        // CLOACINA-T-1086: the agent's versions.
        assert_eq!(back.agent_version.as_deref(), Some("0.13.0"));
        assert_eq!(back.plugin_interface_version, Some(9));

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
            workflow_secret_refs: Vec::new(),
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
        // CLOACINA-T-1723: an agent of 0.15.0 sends no `removed_keys`.
        let success = AgentOutcome::Success {
            context: serde_json::json!({}),
            removed_keys: Vec::new(),
        };
        let json = serde_json::to_string(&success).unwrap();
        assert_eq!(json, r#"{"kind":"success","context":{}}"#);
        let back: AgentOutcome = serde_json::from_str(&json).unwrap();
        assert!(
            matches!(back, AgentOutcome::Success { removed_keys, .. } if removed_keys.is_empty())
        );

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
        // CLOACINA-T-0633's FleetExecutor + the agent both depend on this constant.
        assert_eq!(AGENT_RECIPIENT_PREFIX, "agent:");
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, "abc-123");
        assert_eq!(recipient, "agent:abc-123");
    }

    /// CLOACINA-T-1488: an answer of an older server asks for no renewal, and
    /// an answer that asks for none has the bytes of an older server.
    #[test]
    fn a_heartbeat_answer_of_an_older_server_asks_for_no_renewal() {
        let old = r#"{"protocol_version":1,"replenish_keys":0}"#;
        let answer: AgentHeartbeatResponse = serde_json::from_str(old).unwrap();
        assert!(!answer.renew_key);
        assert_eq!(serde_json::to_string(&answer).unwrap(), old);
    }

    #[test]
    fn register_request_agent_id_defaults_to_none() {
        let json = r#"{"protocol_version":1,"max_concurrency":4,"target_triple":"x86_64-unknown-linux-gnu"}"#;
        let req: AgentRegisterRequest = serde_json::from_str(json).unwrap();
        assert!(req.agent_id.is_none());
        assert!(req.capabilities.is_empty());
    }

    /// Reads the fixture `name` of `tests/fleet_wire/` as a `T`, writes it
    /// again and compares the bytes.
    fn same_bytes_after_a_round_trip<T>(name: &str, fixture: &str)
    where
        T: serde::de::DeserializeOwned + Serialize,
    {
        let value: T = serde_json::from_str(fixture)
            .unwrap_or_else(|e| panic!("{name}: the fixture does not decode: {e}"));
        let mut written = serde_json::to_string_pretty(&value).unwrap();
        written.push('\n');
        assert_eq!(written, fixture, "{name}: the wire format changed");
    }

    macro_rules! fixture {
        ($name:literal) => {
            (
                $name,
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fleet_wire/",
                    $name,
                    ".json"
                )),
            )
        };
    }

    /// CLOACINA-T-1448: the wire format of each message stays the same. Each
    /// fixture holds a message with each field set, and the agent result
    /// holds each outcome, failure class, refusal reason and retry hint. The
    /// code from before the move of the protocol to its own crate wrote the
    /// fixtures.
    #[test]
    fn each_message_reads_and_writes_the_fixture_bytes() {
        let (n, f) = fixture!("agent_register_request");
        same_bytes_after_a_round_trip::<AgentRegisterRequest>(n, f);
        let (n, f) = fixture!("agent_register_response");
        same_bytes_after_a_round_trip::<AgentRegisterResponse>(n, f);
        let (n, f) = fixture!("agent_heartbeat_request");
        same_bytes_after_a_round_trip::<AgentHeartbeatRequest>(n, f);
        let (n, f) = fixture!("agent_heartbeat_response");
        same_bytes_after_a_round_trip::<AgentHeartbeatResponse>(n, f);
        let (n, f) = fixture!("agent_key_replenish_request");
        same_bytes_after_a_round_trip::<AgentKeyReplenishRequest>(n, f);
        let (n, f) = fixture!("agent_key_replenish_response");
        same_bytes_after_a_round_trip::<AgentKeyReplenishResponse>(n, f);
        let (n, f) = fixture!("agent_key_renew_request");
        same_bytes_after_a_round_trip::<AgentKeyRenewRequest>(n, f);
        let (n, f) = fixture!("agent_key_renew_response");
        same_bytes_after_a_round_trip::<AgentKeyRenewResponse>(n, f);
        let (n, f) = fixture!("work_packet");
        same_bytes_after_a_round_trip::<WorkPacket>(n, f);
        let (n, f) = fixture!("cancel_packet");
        same_bytes_after_a_round_trip::<CancelPacket>(n, f);
        let (n, f) = fixture!("agent_result_request");
        same_bytes_after_a_round_trip::<Vec<AgentResultRequest>>(n, f);
        let (n, f) = fixture!("agent_result_response");
        same_bytes_after_a_round_trip::<AgentResultResponse>(n, f);
        let (n, f) = fixture!("agent_undecodable_request");
        same_bytes_after_a_round_trip::<AgentUndecodableRequest>(n, f);
        let (n, f) = fixture!("agent_undecodable_response");
        same_bytes_after_a_round_trip::<AgentUndecodableResponse>(n, f);
    }
}
