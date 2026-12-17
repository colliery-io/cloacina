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

//! The server's `TaskExecutor` backend: it sends work to remote agents and
//! waits for their report. It writes the result through the shared
//! [`cloacina::executor::TaskResultHandler`]. So the thread executor and the
//! fleet executor make **identical** state writes (CLOACINA-T-0633).
//!
//! Real (CLOACINA-T-0633 Tier B):
//! - **Context inlining**: the shared
//!   [`cloacina::executor::TaskContextBuilder`] makes the merged dependency
//!   context. The thread executor uses the same logic, byte for byte. So a
//!   task on the fleet gets the same input context as a task in the process.
//! - **Artifact ref**: the executor reads it from `workflow_packages` for the
//!   task's package, in the agent's tenant. Active means a success that no
//!   newer build replaces.
//! - **Agent selection**: [`crate::agent_registry::select_fleet_agent`]
//!   reads the live roster from the database. An agent is eligible when all
//!   of these are true:
//!   - it is in the task's tenant and pool;
//!   - it loads the plugin interface of the package;
//!   - it runs on a platform that the package has a build for;
//!   - it has a free slot and room for the CPU and memory requests of the
//!     task, with the tasks that it already has.
//!
//!   Of the eligible agents, the agent with the least free memory wins. Then
//!   the agent with the most free slots wins, then the lowest agent id. When
//!   no agent is eligible, the task row records why, and the task waits. For
//!   some plugin interface mismatches the task fails at once.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cloacina::dal::unified::FleetAgent;
use cloacina::dal::unified::workflow_packages::DispatchPackage;
use cloacina::dal::unified::workflow_secret_refs::WorkflowSecretRef;
use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::dispatcher::{
    DispatchError, ExecutionResult, ExecutorMetrics, TaskExecutor, TaskReadyEvent,
};
use cloacina::error::{ExecutorError, TaskError};
use cloacina::executor::types::ClaimedTask;
use cloacina::executor::{TaskContextBuilder, TaskResultHandler};
use cloacina::models::delivery_outbox::NewDeliveryOutbox;
use cloacina::retry::RetryHint;
use cloacina::retry::RetryPolicy;
use cloacina::security::{
    SecretGrant, SecretRefusal, decode_pool_public_key, record_secret_refusal,
    resolve_and_wrap_secrets, secret_bindings, secret_ref_names,
};
use cloacina::task::TaskNamespace;
use cloacina::{Context, SecretResolver};
use cloacina_api_types::{TaskPlacement, TaskWaitReason};
use cloacina_fleet_protocol::{
    AGENT_PROTOCOL_VERSION, AGENT_RECIPIENT_PREFIX, AgentOutcome, AgentResultRequest, ArtifactRef,
    CANCEL_PACKET_KIND, CancelPacket, FailureClassification, WORK_PACKET_KIND, WorkPacket,
    WrappedSecret,
};
use std::collections::BTreeSet;
use tracing::{debug, info, warn};

use crate::agent_registry::{
    AgentRegistry, TaskDemand, fleet_load, over_committed, select_fleet_agent,
};
use crate::fleet_coordinator::FleetCoordinator;

/// How long the server waits for the agent's report past the task's time
/// limit (CLOACINA-T-1014). The agent starts its clock when the task starts.
/// That is after it took the packet and loaded the package. Its report also
/// needs a moment to arrive. Without the grace, the server gives up on a task
/// at the same moment that the agent reports its timeout.
pub(crate) const RESULT_WAIT_GRACE: Duration =
    Duration::from_secs(cloacina_fleet_protocol::RESULT_WAIT_GRACE_SECONDS);

/// The longest time that the server waits past the result wait for a packet
/// that its agent still holds (CLOACINA-T-1251,
/// [`FleetExecutor::wait_on_held_packet`]).
const LATE_REPORT_WINDOW: Duration =
    Duration::from_secs(cloacina_fleet_protocol::LATE_REPORT_WINDOW_SECONDS);

/// How often the late wait reads the packet's outbox row.
const LATE_REPORT_POLL: Duration = Duration::from_secs(5);

/// How long the lease of a held packet can go without a renewal before the
/// late wait ends: four of the default heartbeats. Only the reads that the
/// database answered count. Thus, when the agent cannot renew a lease during
/// an outage, the lease gets the full period again after the database comes
/// back.
const LATE_REPORT_LEASE_FRESH: Duration = Duration::from_secs(60);

/// The time limits of a fleet task (CLOACINA-T-1014).
///
/// A task with a time limit of its own (`#[task(timeout_seconds = N)]`,
/// `@task(timeout_seconds=N)`) gets that limit. Each other task gets
/// `default`. No task gets more than `max`. The limit goes to the agent in the
/// work packet. The server waits for the result for that limit plus a short
/// grace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FleetTaskTimeLimits {
    /// The limit of a task that sets none.
    pub default: Duration,
    /// The longest limit a task can get.
    pub max: Duration,
}

impl FleetTaskTimeLimits {
    /// Seconds a task with no limit of its own gets.
    pub const DEFAULT_SECONDS: u64 = 300;
    /// The longest limit a task can ask for, in seconds (24 hours).
    pub const DEFAULT_MAX_SECONDS: u64 = 86_400;

    /// Builds the limits from the server's settings. Fails on a value that the
    /// server cannot run with. Thus a bad setting stops the start, and tasks do
    /// not time out at once later.
    pub fn from_seconds(default_seconds: u64, max_seconds: u64) -> Result<Self, String> {
        if default_seconds == 0 || max_seconds == 0 {
            return Err("the fleet task time limits must be greater than 0 seconds".to_string());
        }
        if max_seconds > u32::MAX as u64 {
            return Err(format!(
                "the maximum fleet task time limit ({max_seconds} s) is above {} s",
                u32::MAX
            ));
        }
        if default_seconds > max_seconds {
            return Err(format!(
                "the default fleet task time limit ({default_seconds} s) is above the \
                 maximum ({max_seconds} s)"
            ));
        }
        Ok(Self {
            default: Duration::from_secs(default_seconds),
            max: Duration::from_secs(max_seconds),
        })
    }

    /// The limit that one task gets: its own limit or the default, but not more
    /// than the maximum. The unit is whole seconds: a part of a second counts as
    /// one second.
    pub(crate) fn limit_for(&self, own: Option<Duration>) -> TaskTimeLimit {
        let asked = own.unwrap_or(self.default);
        let capped = asked > self.max;
        let limit = if capped { self.max } else { asked };
        let mut seconds = limit.as_secs();
        if limit.subsec_nanos() > 0 {
            seconds += 1;
        }
        let seconds = seconds.clamp(1, u32::MAX as u64) as u32;
        TaskTimeLimit {
            seconds,
            capped_from: capped.then_some(asked),
        }
    }
}

impl Default for FleetTaskTimeLimits {
    fn default() -> Self {
        Self {
            default: Duration::from_secs(Self::DEFAULT_SECONDS),
            max: Duration::from_secs(Self::DEFAULT_MAX_SECONDS),
        }
    }
}

/// The time limit of one dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TaskTimeLimit {
    /// What the work packet carries and the agent enforces.
    pub(crate) seconds: u32,
    /// The limit the task asked for, when it was above the maximum.
    pub(crate) capped_from: Option<Duration>,
}

impl TaskTimeLimit {
    /// How long the server waits for the agent's report.
    pub(crate) fn result_wait(&self) -> Duration {
        Duration::from_secs(self.seconds as u64) + RESULT_WAIT_GRACE
    }
}

/// The error that the shared result handler gets for an agent's failure
/// report.
///
/// The message keeps the task's own error text, because a retry condition
/// (`ErrorPattern`, `TransientOnly`) tests that text. A task that ran past its
/// time limit on the agent is a timeout, the same as on the in-process
/// executor.
///
/// The task's retry hint (CLOACINA-T-1354) goes on the error. Then the result
/// handler refuses a retry after `Never`, and waits at least the wait of
/// `After`. The in-process executor does the same.
fn agent_failure_error(
    task_name: &str,
    message: &str,
    classification: FailureClassification,
    retry_hint: Option<RetryHint>,
) -> ExecutorError {
    if classification == FailureClassification::Timeout {
        return ExecutorError::TaskTimeout;
    }
    ExecutorError::TaskExecution(TaskError::execution_failed(
        task_name,
        format!("agent failure ({:?}): {}", classification, message),
        retry_hint,
    ))
}

/// The outbox row of a cancel message (CLOACINA-T-1028). It is a push of kind
/// [`CANCEL_PACKET_KIND`] to `recipient`, with a [`CancelPacket`] as payload.
fn cancel_row(
    recipient: String,
    tenant_id: Option<String>,
    task_execution_id: &str,
    dispatch_id: &str,
    reason: &str,
) -> Result<NewDeliveryOutbox, serde_json::Error> {
    let payload = serde_json::to_vec(&CancelPacket {
        protocol_version: AGENT_PROTOCOL_VERSION,
        task_execution_id: task_execution_id.to_string(),
        dispatch_id: dispatch_id.to_string(),
        reason: reason.to_string(),
    })?;
    Ok(NewDeliveryOutbox {
        recipient,
        kind: CANCEL_PACKET_KIND.to_string(),
        tenant_id,
        payload,
    })
}

/// Tells the agent that has a packet to stop its work. The packet is a task
/// dispatch that the server gave up on (CLOACINA-T-1028). Or it is a reactor
/// that the server takes from the agent (CLOACINA-A-0024).
///
/// The message goes to the agent that has the packet now. The outbox row of
/// the packet names that agent, and the rows of a dead agent move to a live
/// one. A packet with an ack needs no cancel, because its work ended.
///
/// This is best effort: the function logs a failure. Then the work ends at its
/// time limit, when the agent kills it. `id` is the task execution id or the
/// reactor's stop id, for the log. `dispatch_id` is what the agent stops; for
/// a reactor, it is the stop id.
#[allow(clippy::too_many_arguments)]
// Cognitive complexity 35 (limit 25): CLOACINA-T-1562 splits this function.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn send_cancel(
    outbox_dal: &cloacina::dal::DAL,
    delivery_wake: &cloacina::delivery::WakeHandle,
    id: &str,
    packet_row_id: Option<i64>,
    agent_id: &str,
    tenant_id: Option<String>,
    dispatch_id: &str,
    reason: &str,
) {
    let mut recipient = format!("{AGENT_RECIPIENT_PREFIX}{agent_id}");
    if let Some(row_id) = packet_row_id {
        match outbox_dal.delivery_outbox().get(row_id).await {
            Ok(Some(row)) if row.acked_at.is_some() => return,
            Ok(Some(row)) => recipient = row.recipient,
            Ok(None) => return,
            Err(e) => debug!(
                task_id = %id,
                error = %e,
                "fleet: could not read the packet's outbox row; the cancel goes to the \
                 agent the packet was sent to"
            ),
        }
    }
    let row = match cancel_row(recipient, tenant_id, id, dispatch_id, reason) {
        Ok(row) => row,
        Err(e) => {
            warn!(task_id = %id, error = %e, "fleet: serialize CancelPacket");
            return;
        }
    };
    match outbox_dal.delivery_outbox().enqueue(row).await {
        Ok(_) => {
            metrics::counter!("cloacina_fleet_cancels_sent_total").increment(1);
            delivery_wake.wake();
            info!(
                task_id = %id,
                dispatch_id,
                "fleet: cancel sent for the dispatch the server gave up on"
            );
        }
        Err(e) => warn!(
            task_id = %id,
            error = %e,
            "fleet: could not enqueue the cancel; the work ends at its time limit"
        ),
    }
}

/// How long a task waits before the next dispatch try when no agent can take
/// it (CLOACINA-T-1012). The delay is short, so the task soon gets a free slot
/// or a new agent. The delay is long enough that a queue of waiting tasks does
/// not read the roster on each scheduler tick.
const NO_CAPACITY_RETRY_DELAY: Duration = Duration::from_secs(2);

/// The default of `--fleet-artifact-fetch-wait-s` (CLOACINA-T-1064). It is how
/// long a task waits, per attempt, while agents cannot fetch its package
/// artifact.
///
/// Some artifacts are still on their way: a build finishes, a replica catches
/// up, or a server restarts. Such an artifact arrives in seconds to a few
/// minutes. An artifact that the server deleted never arrives. 300 s covers a
/// rolling restart of the server. It is also the default time limit of a fleet
/// task ([`FleetTaskTimeLimits::DEFAULT_SECONDS`]). Thus a task without its
/// artifact fails at about the same time as a task that hangs.
pub const DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS: u64 = 300;

/// The longest delay before the next dispatch try of a task that waits for
/// its package artifact (CLOACINA-T-1064).
const ARTIFACT_FETCH_RETRY_DELAY_MAX: Duration = Duration::from_secs(30);

/// The delay before the next dispatch try of a task whose artifact an agent
/// cannot fetch. `waited` is the time since the first such refusal of the
/// attempt.
///
/// The delay is the time waited so far, from [`NO_CAPACITY_RETRY_DELAY`] up
/// to [`ARTIFACT_FETCH_RETRY_DELAY_MAX`]. Thus the tries come at about 2, 4,
/// 8, 16 and 32 s, then each 30 s after the first refusal. A server that
/// restarts thus does not get a dispatch each 2 s from each waiting task. The
/// delay is not more than the time that remains of `limit`. Thus the last try
/// comes at the limit, not up to 30 s after it.
fn artifact_fetch_retry_delay(waited: Duration, limit: Duration) -> Duration {
    let left = limit.saturating_sub(waited);
    waited
        .clamp(NO_CAPACITY_RETRY_DELAY, ARTIFACT_FETCH_RETRY_DELAY_MAX)
        .min(left.max(NO_CAPACITY_RETRY_DELAY))
}

/// The error of an attempt that ends because agents cannot fetch the task's
/// package artifact for the full wait (CLOACINA-T-1064).
fn artifact_fetch_gave_up_message(
    agent_message: &str,
    waited: Duration,
    limit: Duration,
) -> String {
    format!(
        "agent could not fetch the package artifact (ArtifactFetchFailed): {}; \
         gave up after {} s (limit {} s)",
        agent_message,
        waited.as_secs(),
        limit.as_secs()
    )
}

/// How often the executor refreshes its task claim while it waits for the
/// agent's report. This value must stay well below the threshold of the stale
/// claim sweeper (60 s). Otherwise the sweeper takes back a long fleet task
/// and the server sends it again.
const FLEET_CLAIM_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

/// How old the claim heartbeat of a fleet dispatch must be before another
/// replica takes over its wait (CLOACINA-T-1084). This is the default
/// threshold of the stale claim sweeper: three missed heartbeats of
/// `FLEET_CLAIM_HEARTBEAT_INTERVAL`.
pub const TAKEOVER_STALE_AFTER: Duration = Duration::from_secs(60);

/// How often each fleet executor looks for fleet dispatches whose replica
/// stopped (CLOACINA-T-1084). Thus a takeover comes 60 to 75 s after the
/// replica stops.
pub const TAKEOVER_INTERVAL: Duration = Duration::from_secs(15);

/// A spawned task that stops when the guard drops. The claim heartbeat of a
/// dispatch must end with the dispatch. If a dropped `execute` future left its
/// heartbeat on, the heartbeat holds the claim for ever. Then no replica can
/// take over the dispatch (CLOACINA-T-1084).
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl AbortOnDrop {
    fn abort(&self) {
        self.0.abort();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Renews the claim of `runner_id` on a task each
/// [`FLEET_CLAIM_HEARTBEAT_INTERVAL`], until the guard drops.
fn spawn_claim_heartbeat(
    dal: cloacina::dal::DAL,
    task_execution_id: UniversalUuid,
    runner_id: UniversalUuid,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(FLEET_CLAIM_HEARTBEAT_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            if let Err(e) = dal
                .task_execution()
                .heartbeat(task_execution_id, runner_id)
                .await
            {
                warn!(task_id = %task_execution_id, error = %e, "fleet: claim heartbeat error");
            }
        }
    }))
}

/// What a fleet executor did with one dispatch whose replica stopped
/// ([`FleetExecutor::take_over_stale_dispatches`], CLOACINA-T-1084).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takeover {
    /// The packet is still open: this replica waits for the report.
    Waiting,
    /// The database holds the agent's report: this replica takes it.
    StoredReport,
    /// No report comes: the packet has its ack and the database holds no
    /// report, or the row does not exist. The row goes back to the stale claim
    /// sweeper.
    Lost,
}

impl Takeover {
    fn as_str(self) -> &'static str {
        match self {
            Takeover::Waiting => "waiting",
            Takeover::StoredReport => "stored_report",
            Takeover::Lost => "lost",
        }
    }
}

/// CLOACINA-T-1518: split the secrets of a task into the stored secrets to
/// wrap and the workflow secrets to send by name.
///
/// - `secret_names`: the stored secrets that the run binds.
/// - `grant`: the names that the package may get.
/// - `workflow`: the workflow secrets of the tenant among those names.
///
/// A workflow secret that the task may get (bound or declared) goes to it
/// only when the tenants file names `package` for it. Else the result is
/// `Err((name, refusal text))`, and the server refuses the dispatch, as for
/// a name outside the grant. The same check applies to a run binding to a
/// workflow secret.
pub fn split_workflow_secrets(
    package: &str,
    secret_names: &[String],
    grant: &SecretGrant,
    workflow: &[WorkflowSecretRef],
) -> Result<(Vec<String>, Vec<String>), (String, String)> {
    let mut refs = Vec::new();
    for reference in workflow {
        let wanted = secret_names.contains(&reference.name) || grant.permits(&reference.name);
        if !wanted {
            continue;
        }
        if !reference.permits_package(package) {
            return Err((
                reference.name.clone(),
                crate::secrets::workflow_secret_refusal(&reference.name, package),
            ));
        }
        refs.push(reference.name.clone());
    }
    let stored = secret_names
        .iter()
        .filter(|name| !refs.contains(name))
        .cloned()
        .collect();
    Ok((stored, refs))
}

/// CLOACINA-T-0861 / COLLIERY-I-0132 (D-2/D-5): builds the secret resolver for a fleet
/// dispatch. The resolver reads only granted secrets, and HPKE-wraps the
/// secrets of a task.
///
/// This is the seam between two parts. The fleet dispatch path gets the
/// task's `$secret` names and checks them against the package's declared
/// secrets. It then uses a one-time pooled key, wraps the secrets and attaches
/// them. The tenant secrets subsystem gives the tenant→`org_id` mapping and the
/// server KEK. Without a factory, fleet tasks that use secrets fail closed at
/// dispatch. The server never sends a secret as plaintext.
#[async_trait]
pub trait FleetSecretResolverFactory: Send + Sync {
    /// Builds a fail-closed [`SecretResolver`] for `tenant`. The resolver reads
    /// only the stored secrets in `allowed` (CLOACINA-T-1081: the grant of the
    /// task, from what `package` declares). `None` means that this deployment
    /// cannot resolve secrets for that scope. The dispatch then fails closed.
    async fn resolver_for(
        &self,
        tenant: &str,
        package: &str,
        allowed: &BTreeSet<String>,
    ) -> Option<Arc<dyn SecretResolver>>;
}

/// Whether this server starts agents for waiting work (CLOACINA-T-1029). It
/// is true when an actuator is active and the autoscaler is on. The server sets
/// it once at start.
static AUTOSCALED_AGENTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Records that this server starts agents for waiting work. Then the dispatch
/// gate ([`FleetExecutor`]'s `has_capacity`) lets each task through to the
/// agent selection. Thus a task for a pool with zero agents waits there.
pub fn set_autoscaled_agents(on: bool) {
    AUTOSCALED_AGENTS.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn autoscaled_agents() -> bool {
    AUTOSCALED_AGENTS.load(std::sync::atomic::Ordering::Relaxed)
}

pub struct FleetExecutor {
    dal: cloacina::dal::DAL,
    /// CLOACINA-T-0781: the ADMIN (public-schema) DAL. The executor uses it ONLY to
    /// add rows to `delivery_outbox`. Delivery is global to the server. One relay
    /// and one WS sink drain the outbox of the admin schema, and the admin NOTIFY
    /// wakes them. Thus the WorkPackets of a per-tenant runner must go into the
    /// admin outbox, with a tenant tag, to get to the agents. For the global
    /// runner, this is the same as `dal`.
    outbox_dal: cloacina::dal::DAL,
    agent_registry: Arc<AgentRegistry>,
    coordinator: Arc<FleetCoordinator>,
    delivery_wake: cloacina::delivery::WakeHandle,
    result_handler: TaskResultHandler,
    /// The server's `Runtime`, shared with the runner. The executor uses it only
    /// to read the `dependencies()` of a task. Then the work packet can hold the
    /// merged dependency context. The agent runs the cdylib, not the server. The
    /// server needs only the dependency list of the loaded task.
    runtime: Arc<cloacina::Runtime>,
    /// The shared dependency context resolver (CLOACINA-T-0633). Its logic is the same as
    /// in the thread executor. Thus a task on the fleet gets the same input context
    /// as a task in the process.
    context_builder: TaskContextBuilder,
    /// The name that `TaskExecutor::name()` gives. The default is `"fleet"`. It is
    /// the executor key that operators use in the dispatcher routing.
    name: String,
    /// The identity of this executor for the atomic task claim. The scheduler
    /// selects more `Ready` tasks than it needs. For the `public` tenant, the
    /// global runner and the per-tenant runner both poll the same rows. The
    /// executor removes duplicates with `claim_for_runner`, as ThreadTaskExecutor
    /// does. Without it, the server sends a fleet task again when the task runs
    /// longer than one poll.
    instance_id: UniversalUuid,
    /// CLOACINA-T-0861 / D-5: builds the resolver that reads only granted secrets.
    /// The resolver HPKE-wraps the secrets of a task to a one-time pooled agent
    /// key. `None` on a deployment with no secrets subsystem. Then a task that
    /// uses secrets fails closed at dispatch. See
    /// [`FleetSecretResolverFactory`].
    secret_resolver_factory: Option<Arc<dyn FleetSecretResolverFactory>>,
    /// CLOACINA-T-1014: the default and the maximum time limit of a task.
    time_limits: FleetTaskTimeLimits,
    /// CLOACINA-T-1064: how long a task waits, per attempt, while agents
    /// cannot fetch its package artifact. Zero: no wait.
    artifact_fetch_wait: Duration,
    /// CLOACINA-T-1349: whether the takeover holds after a database outage.
    /// See [`FleetExecutor::take_over_stale_dispatches`].
    takeover_hold: std::sync::Mutex<TakeoverHold>,
    /// CLOACINA-T-1349: how long the takeover holds once the database is
    /// back: [`TAKEOVER_STALE_AFTER`].
    takeover_hold_for: Duration,
}

/// What the takeover knows of the database (CLOACINA-T-1349). The agent sweep
/// has the same states (CLOACINA-T-1191).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeoverHold {
    /// The last pass read the database: takeovers go on as usual.
    Off,
    /// A pass failed: the database is away. No takeover occurs.
    Outage,
    /// The database came back: no takeover occurs before this instant.
    Until(Instant),
}

/// Why the executor did not wrap the secrets of a dispatch (CLOACINA-T-1172).
#[derive(Debug)]
enum SecretWrapError {
    /// The attempt fails: there is no resolver or no grant, or a key or a secret
    /// is not usable.
    Failed(String),
    /// The task waits and keeps its attempt: the agent has no one-time key, or the
    /// executor cannot read its pool.
    Wait(TaskWaitReason),
}

impl FleetExecutor {
    pub fn new(
        dal: cloacina::dal::DAL,
        outbox_dal: cloacina::dal::DAL,
        agent_registry: Arc<AgentRegistry>,
        coordinator: Arc<FleetCoordinator>,
        delivery_wake: cloacina::delivery::WakeHandle,
        result_handler: TaskResultHandler,
        runtime: Arc<cloacina::Runtime>,
    ) -> Self {
        // CLOACINA-T-1047: the input context has the same size limits as the
        // result context.
        let context_builder = TaskContextBuilder::new(dal.clone())
            .with_context_limits(result_handler.context_limits());
        let instance_id = UniversalUuid::new_v4();
        Self {
            dal,
            outbox_dal,
            agent_registry,
            coordinator,
            delivery_wake,
            // CLOACINA-T-1013, CLOACINA-A-0017: the terminal writes of a result apply only while
            // this executor holds the claim on the task. A result that comes
            // back after the claim moved (a stale-claim sweep, another
            // replica) changes no state.
            result_handler: result_handler.with_runner_id(instance_id),
            runtime,
            context_builder,
            name: "fleet".to_string(),
            instance_id,
            secret_resolver_factory: None,
            time_limits: FleetTaskTimeLimits::default(),
            artifact_fetch_wait: Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
            takeover_hold: std::sync::Mutex::new(TakeoverHold::Off),
            takeover_hold_for: TAKEOVER_STALE_AFTER,
        }
    }

    /// CLOACINA-T-1349: set how long the takeover holds after a database
    /// outage, once the database is back. The server uses
    /// [`TAKEOVER_STALE_AFTER`]; tests set a shorter hold.
    pub fn with_takeover_hold(mut self, hold: Duration) -> Self {
        self.takeover_hold_for = hold;
        self
    }

    fn set_takeover_hold(&self, hold: TakeoverHold) {
        *self.takeover_hold.lock().unwrap_or_else(|e| e.into_inner()) = hold;
    }

    /// CLOACINA-T-1064: set how long a task waits, per attempt, while agents
    /// cannot fetch its package artifact (the server's
    /// `--fleet-artifact-fetch-wait-s`). Zero: the first such refusal fails
    /// the attempt.
    pub fn with_artifact_fetch_wait(mut self, wait: Duration) -> Self {
        self.artifact_fetch_wait = wait;
        self
    }

    /// CLOACINA-T-1014: set the default and the maximum time limit of a task
    /// (the server's `--fleet-task-timeout-s` and `--fleet-task-timeout-max-s`).
    pub fn with_task_time_limits(mut self, time_limits: FleetTaskTimeLimits) -> Self {
        self.time_limits = time_limits;
        self
    }

    /// CLOACINA-T-0861 / D-5: attaches the factory of the secret resolver. The
    /// fleet uses it to deliver the secrets of each execution. Attach it when the
    /// server secrets subsystem (tenant→`org_id`, KEK, grants) exists. Until then,
    /// the executor runs with `None`, and fleet tasks that use secrets fail
    /// closed.
    pub fn with_secret_resolver_factory(
        mut self,
        factory: Arc<dyn FleetSecretResolverFactory>,
    ) -> Self {
        self.secret_resolver_factory = Some(factory);
        self
    }

    /// CLOACINA-T-0861 / D-5: resolves the secrets that this task names with
    /// `$secret`, and HPKE-wraps them. The key is a ONE-TIME pooled key, taken
    /// from the selected agent.
    ///
    /// Returns `(wrapped_secrets, Some(key_id))` on success. The function fails
    /// closed: it NEVER sends plaintext and NEVER uses a key again.
    ///
    /// It returns [`SecretWrapError::Failed`] when no resolver factory exists,
    /// or when the scope has no grant or no resolver. The caller then fails the
    /// attempt. It returns [`SecretWrapError::Wait`] when the one-time key pool
    /// of the agent is empty or unreadable. The task then waits and keeps its
    /// attempt (CLOACINA-T-1172). All secrets of one dispatch wrap to the SAME
    /// key.
    async fn wrap_task_secrets(
        &self,
        namespace: &TaskNamespace,
        agent_id: &str,
        execution_id: &str,
        secret_names: &[String],
        grant: &SecretGrant,
    ) -> Result<(Vec<WrappedSecret>, Option<String>), SecretWrapError> {
        let Some(factory) = self.secret_resolver_factory.as_ref() else {
            return Err(SecretWrapError::Failed(format!(
                "task references {} secret(s) {:?} but this server has no secret \
                 resolver configured (CLOACINA_SECRET_KEK unset / secrets subsystem \
                 not wired) — refusing to dispatch (no plaintext fallback)",
                secret_names.len(),
                secret_names
            )));
        };
        let Some(resolver) = factory
            .resolver_for(
                &namespace.tenant_id,
                &namespace.package_name,
                &grant.allowed,
            )
            .await
        else {
            return Err(SecretWrapError::Failed(format!(
                "no secret grants/resolver for tenant '{}' package '{}'",
                namespace.tenant_id, namespace.package_name
            )));
        };
        // Consume a ONE-TIME pooled key from the selected agent (D-5), from the
        // pool every replica shares (CLOACINA-T-1172). An empty pool sends
        // nothing — the server never reuses a key or sends plaintext — and the
        // task waits; the heartbeat replenish signal refills the pool.
        let key = match self.agent_registry.consume_secret_key(agent_id).await {
            Ok(Some(key)) => key,
            Ok(None) => {
                return Err(SecretWrapError::Wait(TaskWaitReason::new(
                    TaskWaitReason::SECRET_KEYS,
                    format!(
                        "agent {agent_id} has no one-time secret key left; the task waits \
                         for the agent to add keys at its next heartbeat (a key is never \
                         reused, a secret never sent in plain text)"
                    ),
                )));
            }
            Err(e) => {
                return Err(SecretWrapError::Wait(TaskWaitReason::new(
                    TaskWaitReason::DISPATCH_RETRY,
                    format!(
                        "the server could not read the one-time secret keys of agent \
                         {agent_id} ({e}); it tries again"
                    ),
                )));
            }
        };
        let pubkey = decode_pool_public_key(&key).map_err(|e| {
            SecretWrapError::Failed(format!("decode consumed pool public key: {e}"))
        })?;
        let wrapped =
            resolve_and_wrap_secrets(resolver.as_ref(), secret_names, execution_id, &pubkey)
                .await
                .map_err(|e| SecretWrapError::Failed(format!("resolve+wrap secrets: {e}")))?;
        Ok((wrapped, Some(key.key_id)))
    }

    /// CLOACINA-T-1518: the workflow secrets of the tenant among the names
    /// that the task may get. These are the names that its run binds and
    /// that its package declares (through the bindings). With no name, no
    /// read.
    async fn workflow_secrets_of(
        &self,
        secret_names: &[String],
        grant: &SecretGrant,
    ) -> Result<Vec<WorkflowSecretRef>, String> {
        let candidates: BTreeSet<String> = secret_names
            .iter()
            .chain(grant.allowed.iter())
            .cloned()
            .collect();
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let candidates: Vec<String> = candidates.into_iter().collect();
        self.dal
            .workflow_secret_refs(self.dal.tenant_label())
            .get_many(&candidates)
            .await
            .map_err(|e| format!("the workflow secrets of the tenant were not read: {e}"))
    }

    /// CLOACINA-T-1172: the chosen agent has no one-time key for the task's
    /// secrets, or the executor cannot read the pool. This takes the placement
    /// back and puts the task back in the queue with its attempt kept, as a wait
    /// for capacity does. The start has no stamp yet, so the task is still
    /// `Ready`.
    async fn defer_for_secret_keys(
        &self,
        event: &TaskReadyEvent,
        why: &TaskWaitReason,
    ) -> ExecutionResult {
        if why.code == TaskWaitReason::SECRET_KEYS {
            metrics::counter!("cloacina_fleet_secret_key_waits_total").increment(1);
        }
        if let Err(e) = self
            .dal
            .task_execution()
            .clear_fleet_placement(event.task_execution_id)
            .await
        {
            warn!(
                task_id = %event.task_execution_id,
                error = %e,
                "fleet: could not take the placement back; it ends with the claim"
            );
        }
        info!(
            task_id = %event.task_execution_id,
            code = %why.code,
            "fleet: the task waits: {}", why.message
        );
        self.defer_for_capacity(event, why).await
    }

    /// Tells the agent to stop the work of a dispatch that the server gave up on
    /// (CLOACINA-T-1028, amends CLOACINA-A-0017 rule 5).
    ///
    /// The message goes to the agent that has the packet now. The outbox row of
    /// the packet names that agent, and the rows of a dead agent move to a live
    /// one. An acked packet needs no cancel, because its work ended. This is best
    /// effort: the function logs a failure. Then the attempt ends at its time
    /// limit, when the agent kills it.
    async fn cancel_dispatch(
        &self,
        task_execution_id: UniversalUuid,
        packet_row_id: Option<i64>,
        agent_id: &str,
        tenant_id: Option<String>,
        dispatch_id: &str,
        reason: &str,
    ) {
        send_cancel(
            &self.outbox_dal,
            &self.delivery_wake,
            &task_execution_id.0.to_string(),
            packet_row_id,
            agent_id,
            tenant_id,
            dispatch_id,
            reason,
        )
        .await;
    }

    /// Puts the task back in the queue for a later dispatch try, and uses no
    /// retry attempt (CLOACINA-T-1012). This is for "no agent can take it now": no
    /// live agent of the tenant has a free slot. That is a wait for capacity, not
    /// a failure of the task. Use it only for a dispatch that has no start stamp:
    /// the task must still be `Ready`. After the start, use
    /// [`defer_refused_for_capacity`](Self::defer_refused_for_capacity).
    ///
    /// The task row records `why` (CLOACINA-T-1148), in the same write.
    async fn defer_for_capacity(
        &self,
        event: &TaskReadyEvent,
        why: &TaskWaitReason,
    ) -> ExecutionResult {
        metrics::counter!("cloacina_fleet_dispatch_deferred_total").increment(1);
        let not_before = cloacina::database::universal_types::UniversalTimestamp(
            chrono::Utc::now()
                + chrono::Duration::from_std(NO_CAPACITY_RETRY_DELAY)
                    .unwrap_or_else(|_| chrono::Duration::seconds(2)),
        );
        match self
            .dal
            .task_execution()
            .defer_dispatch_because(event.task_execution_id, not_before, Some(why))
            .await
        {
            Ok(_) => debug!(
                task_id = %event.task_execution_id,
                code = %why.code,
                why = %why.message,
                "fleet: no capacity now; the task waits and keeps its attempt"
            ),
            Err(e) => warn!(
                task_id = %event.task_execution_id,
                error = %e,
                "fleet: could not delay the next dispatch try; the task stays Ready"
            ),
        }
        ExecutionResult::skipped(event.task_execution_id)
    }

    /// [`defer_for_capacity`](Self::defer_for_capacity) for a dispatch that has a
    /// start stamp: the packet got to the agent, and the agent refused it as full
    /// (CLOACINA-T-1043).
    ///
    /// By then the task is `Running` with a start time and no `waiting_since`.
    /// A deferral of a `Ready` task changes nothing for it. So this undoes the
    /// start. The task is `Ready` again with no start time and the same attempt.
    /// Its `waiting_since` is `waiting_before`, the value before the start.
    ///
    /// Thus a refusal does not reset how long the task has waited. The write
    /// applies only while this executor holds the claim (CLOACINA-A-0017).
    async fn defer_refused_for_capacity(
        &self,
        event: &TaskReadyEvent,
        waiting_before: Option<cloacina::database::universal_types::UniversalTimestamp>,
    ) -> ExecutionResult {
        metrics::counter!("cloacina_fleet_dispatch_deferred_total").increment(1);
        self.defer_refused(
            event,
            waiting_before,
            NO_CAPACITY_RETRY_DELAY,
            None,
            &TaskWaitReason::new(
                TaskWaitReason::AGENT_REFUSED,
                "the agent the task was sent to refused it: full or shutting down",
            ),
        )
        .await
    }

    /// Undoes the start of a dispatch that an agent refused. Puts the task back
    /// in the queue for `delay`, with its attempt kept.
    ///
    /// `fetch_wait_since` is `Some` when the agent refused because it cannot fetch
    /// the package artifact (CLOACINA-T-1064). Then the task row records when the
    /// wait for the artifact started, if it does not record that already.
    // Cognitive complexity 35 (limit 25): CLOACINA-T-1562 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn defer_refused(
        &self,
        event: &TaskReadyEvent,
        waiting_before: Option<cloacina::database::universal_types::UniversalTimestamp>,
        delay: Duration,
        fetch_wait_since: Option<cloacina::database::universal_types::UniversalTimestamp>,
        reason: &TaskWaitReason,
    ) -> ExecutionResult {
        let why = reason.message.as_str();
        const WHY_LOG: &str =
            "fleet: the agent did not run the task; it waits and keeps its attempt";
        let not_before = cloacina::database::universal_types::UniversalTimestamp(
            chrono::Utc::now()
                + chrono::Duration::from_std(delay)
                    .unwrap_or_else(|_| chrono::Duration::seconds(2)),
        );
        // A dropped write here would leave the task `Running` with no claim,
        // which nothing recovers. Try again on an error before giving up.
        let mut tries = 0;
        loop {
            tries += 1;
            let tasks = self.dal.task_execution();
            let written = match fetch_wait_since {
                Some(since) => {
                    tasks
                        .defer_dispatch_after_fetch_refusal_because(
                            event.task_execution_id,
                            self.instance_id,
                            not_before,
                            waiting_before,
                            since,
                            Some(reason),
                        )
                        .await
                }
                None => {
                    tasks
                        .defer_dispatch_after_start_because(
                            event.task_execution_id,
                            self.instance_id,
                            not_before,
                            waiting_before,
                            reason,
                        )
                        .await
                }
            };
            match written {
                Ok(true) => {
                    debug!(
                        task_id = %event.task_execution_id,
                        why,
                        delay_ms = delay.as_millis() as u64,
                        WHY_LOG
                    );
                    break;
                }
                Ok(false) => {
                    // The claim moved (a stale-claim sweep) or the task is in
                    // an end state: its state is not this executor's to write.
                    debug!(
                        task_id = %event.task_execution_id,
                        why,
                        "fleet: refused dispatch not put back; this executor no longer \
                         holds the claim, or the task has ended"
                    );
                    break;
                }
                Err(e) if tries < 5 => {
                    debug!(
                        task_id = %event.task_execution_id,
                        error = %e,
                        tries,
                        "fleet: could not put the refused task back; trying again"
                    );
                    tokio::time::sleep(Duration::from_millis(100 * tries)).await;
                }
                Err(e) => {
                    tracing::error!(
                        task_id = %event.task_execution_id,
                        error = %e,
                        "fleet: could not put the refused task back in the queue; \
                         it stays Running with no claim until its workflow times out"
                    );
                    break;
                }
            }
        }
        ExecutionResult::skipped(event.task_execution_id)
    }

    /// Sends a failure before dispatch through the shared `TaskResultHandler`.
    /// Such failures are a namespace parse, a task that the runtime does not
    /// have, a context
    /// build failure, or an artifact that does not exist. Thus the fleet keeps
    /// the failures and retries in the same way as the thread path.
    async fn reconcile_error(
        &self,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
        retry_policy: &RetryPolicy,
        duration: Duration,
        message: String,
    ) -> ExecutionResult {
        let err = ExecutorError::TaskExecution(TaskError::ExecutionFailed {
            message,
            task_id: event.task_name.clone(),
            timestamp: chrono::Utc::now(),
        });
        self.result_handler
            .handle_outcome(event, claimed_task, Err(err), retry_policy, duration)
            .await
    }
}

/// One dispatch of [`FleetExecutor`]'s `execute`: the event, the task under
/// the claim, and the start time of the dispatch.
struct Dispatch<'a> {
    event: &'a TaskReadyEvent,
    claimed_task: ClaimedTask,
    start: Instant,
}

impl<'a> Dispatch<'a> {
    fn new(event: &'a TaskReadyEvent, start: Instant) -> Self {
        Self {
            event,
            claimed_task: ClaimedTask {
                task_execution_id: event.task_execution_id,
                workflow_execution_id: event.workflow_execution_id,
                task_name: event.task_name.clone(),
                attempt: event.attempt,
            },
            start,
        }
    }
}

/// The end of a dispatch before the report of the agent. It holds the result
/// that `execute` gives.
struct Ended(Result<ExecutionResult, DispatchError>);

impl From<ExecutionResult> for Ended {
    fn from(result: ExecutionResult) -> Self {
        Ended(Ok(result))
    }
}

/// The task in the package version that its execution pins
/// (CLOACINA-T-1018, CLOACINA-T-1146).
struct PinnedTask {
    namespace: TaskNamespace,
    /// The task that the server runtime loaded. It is the active version,
    /// which can be different from the pinned version.
    loaded_task: Option<Arc<dyn cloacina::Task>>,
    package: DispatchPackage,
    /// CLOACINA-T-1201: the target of the compiler that built the primary,
    /// not the target of this server.
    primary_target: String,
    retry_policy: RetryPolicy,
    placement: TaskPlacement,
    time_limit: TaskTimeLimit,
    /// CLOACINA-T-0817: the tenant of the work is the tenant of the
    /// namespace. `public` is `Some("public")`, as each other tenant.
    task_tenant: Option<String>,
}

impl PinnedTask {
    /// CLOACINA-T-1027: the pool and the requests of the task.
    fn demand(&self) -> TaskDemand<'_> {
        TaskDemand::of(&self.placement)
    }

    /// CLOACINA-T-0780: an interpreted package (Python) has no cdylib for
    /// one architecture. It runs from its source.
    fn interpreted(&self) -> bool {
        self.package.language.eq_ignore_ascii_case("python")
    }
}

/// The agent that has the placement of a dispatch (CLOACINA-T-1027).
struct PlacedAgent {
    agent_id: String,
    tenant_id: Option<String>,
    target_triple: String,
}

/// The secrets of a work packet (CLOACINA-T-0861, CLOACINA-T-1518).
struct PacketSecrets {
    /// The stored secrets, HPKE-wrapped to one one-time key of the agent.
    wrapped: Vec<WrappedSecret>,
    /// The id of that key. `None` when the task has no stored secret.
    key_id: Option<String>,
    /// The workflow secrets, by name. The agent reads them from its mount.
    workflow_refs: Vec<String>,
}

/// The steps of [`FleetExecutor`]'s `execute`, in the order that they run.
impl FleetExecutor {
    /// Takes the claim on the task row (CLOACINA-A-0017 rule 3: no dispatch
    /// without a claim). Returns `true` when this executor holds the claim.
    ///
    /// The scheduler selects more `Ready` tasks than it needs. For the
    /// `public` tenant, the global runner and the per-tenant runner both poll
    /// the same rows. The scheduler selects a fleet task that runs longer
    /// than one poll again on each tick. The claim makes one call own the
    /// task.
    async fn claim_task(&self, task_execution_id: UniversalUuid) -> bool {
        use cloacina::dal::unified::task_execution::RunnerClaimResult;
        match self
            .dal
            .task_execution()
            .claim_for_runner(task_execution_id, self.instance_id)
            .await
        {
            Ok(RunnerClaimResult::Claimed) => true,
            Ok(RunnerClaimResult::AlreadyClaimed) => {
                debug!(
                    task_id = %task_execution_id,
                    "fleet: task already claimed by another runner — skipping"
                );
                false
            }
            Err(e) => {
                // CLOACINA-T-1013: no dispatch without a claim. Without it two
                // invocations can send the same task to agents. The task stays
                // Ready and the scheduler dispatches it again on a later tick.
                warn!(
                    task_id = %task_execution_id,
                    error = %e,
                    "fleet: claim failed — not dispatching; the task stays Ready"
                );
                false
            }
        }
    }

    /// Shows the workflow execution as `Running` while the agent has its task.
    ///
    /// The claim sets `claimed_by`, not the status. Without this write, the
    /// execution stays `Pending` until the agent reports. The scheduler
    /// dispatches only the tasks of active (`Pending` or `Running`)
    /// executions, so this write is `Pending` to `Running`, or `Running` to
    /// `Running`. The function logs a failed write.
    async fn mark_workflow_running(&self, event: &TaskReadyEvent) {
        if let Err(e) = self
            .dal
            .workflow_execution()
            .update_status(event.workflow_execution_id, "Running")
            .await
        {
            warn!(
                workflow_id = %event.workflow_execution_id,
                error = %e,
                "fleet: failed to mark workflow execution Running"
            );
        }
    }

    /// Releases the claim of this executor on the task row, so that a retry
    /// or a dead-agent reclaim can claim the row again (CLOACINA-T-1349,
    /// CLOACINA-A-0023). A claim that another replica took over stays its
    /// own. The function logs a failed write.
    async fn release_claim(&self, task_execution_id: UniversalUuid) {
        if let Err(e) = self
            .dal
            .task_execution()
            .release_runner_claim(task_execution_id, self.instance_id)
            .await
        {
            warn!(task_id = %task_execution_id, error = %e, "fleet: release claim failed");
        }
    }

    /// The steps of a dispatch while this executor holds the claim. `Err`
    /// holds the result of a dispatch that ended before the report.
    async fn dispatch_under_claim(&self, run: &Dispatch<'_>) -> Result<ExecutionResult, Ended> {
        let pinned = self.resolve_pinned_task(run).await?;
        let runnable_triples = self.runnable_triples(&pinned).await;
        let agent = self.place_on_agent(run, &pinned, &runnable_triples).await?;
        // CLOACINA-T-1045: the task has its place on an agent. The next
        // dispatch of the scheduler pass may now look for its own. (A
        // dispatch that ends before this point releases its turn when it
        // returns.)
        run.event.admission.release();

        let context = self.build_input_context(run, &pinned).await?;
        let artifact = self.artifact_for_agent(&pinned, &agent.target_triple).await;
        let secrets = self
            .secrets_for_packet(run, &pinned, &agent.agent_id, &context)
            .await?;
        // CLOACINA-T-1011: name this dispatch, so only its own report
        // resolves the wait that `send_work_packet` registers.
        let dispatch_id = uuid::Uuid::new_v4().to_string();
        let packet = work_packet(
            run.event,
            &pinned,
            &agent,
            &dispatch_id,
            context,
            artifact,
            secrets,
        );
        let payload = serde_json::to_vec(&packet).map_err(|e| {
            Ended(Err(DispatchError::ExecutionFailed(format!(
                "serialize WorkPacket: {}",
                e
            ))))
        })?;

        let (rx, packet_row_id) = self
            .send_work_packet(run, &pinned.retry_policy, &agent, &dispatch_id, payload)
            .await?;
        let (waiting_before, fetch_wait_before) =
            self.record_open_dispatch(run.event, &dispatch_id).await;
        debug!(
            task_id = %run.event.task_execution_id,
            agent_id = %agent.agent_id,
            "fleet: work packet enqueued + relay woken"
        );

        let report = self
            .await_report(run, &pinned, &agent, &dispatch_id, packet_row_id, rx)
            .await?;
        // CLOACINA-T-1084: the map and the reconcile of the report are shared
        // with a wait taken over from a stopped replica.
        Ok(self
            .reconcile_report(
                run.event,
                &run.claimed_task,
                &pinned.retry_policy,
                run.start,
                &agent.agent_id,
                waiting_before,
                fetch_wait_before,
                report,
            )
            .await)
    }

    /// [`reconcile_error`](Self::reconcile_error) for a step of `run`.
    async fn fail(
        &self,
        run: &Dispatch<'_>,
        retry_policy: &RetryPolicy,
        message: String,
    ) -> ExecutionResult {
        self.reconcile_error(
            run.event,
            &run.claimed_task,
            retry_policy,
            run.start.elapsed(),
            message,
        )
        .await
    }

    /// Reads the task in the package version that its execution pins
    /// (CLOACINA-T-1018). The first task of an execution pins the active
    /// version. Each later task gets that version, also after a newer version
    /// is active.
    ///
    /// The retry policy, the time limit and the placement come from the
    /// metadata document of the pinned version (CLOACINA-T-1146). A version
    /// with no document, or a document that does not list the task, uses the
    /// loaded task. A task that declares no placement is work for the pool
    /// `default` with no request (CLOACINA-T-1027).
    ///
    /// A name that does not parse, a package with no active artifact, or a
    /// failed read fails the attempt.
    async fn resolve_pinned_task(&self, run: &Dispatch<'_>) -> Result<PinnedTask, ExecutionResult> {
        let event = run.event;
        let namespace = match cloacina::parse_namespace(&event.task_name) {
            Ok(ns) => ns,
            // No task to ask: the name does not parse.
            Err(e) => {
                let message = format!("parse_namespace({}): {}", event.task_name, e);
                return Err(self.fail(run, &RetryPolicy::default(), message).await);
            }
        };
        // CLOACINA-T-1014: until the pin is read, the retry policy is the one
        // of the loaded task, or the default.
        let loaded_task = self.runtime.get_task(&namespace);
        let retry_policy = loaded_task
            .as_ref()
            .map(|task| task.retry_policy())
            .unwrap_or_default();
        let task_tenant = Some(namespace.tenant_id.clone());

        // CLOACINA-T-0781: `self.dal` is scoped to a schema, and the packages
        // of a tenant schema have `tenant_id = NULL`: look up by `None`.
        let package = match self
            .dal
            .workflow_packages()
            .resolve_dispatch_for_execution(
                event.workflow_execution_id,
                &namespace.package_name,
                None,
            )
            .await
        {
            Ok(Some(package)) => package,
            Ok(None) => {
                let message = format!(
                    "no active (success, non-superseded) artifact for package `{}` \
                     in tenant {:?}",
                    namespace.package_name, task_tenant
                );
                return Err(self.fail(run, &retry_policy, message).await);
            }
            Err(e) => {
                let message = format!("artifact digest lookup failed: {}", e);
                return Err(self.fail(run, &retry_policy, message).await);
            }
        };
        let primary_target = package.primary_build_target();

        let (retry_policy, own_limit, placement) = match self
            .dal
            .workflow_packages()
            .task_settings_in_version(package.package_id, &namespace.task_id)
            .await
        {
            Ok(Some(pinned)) => (pinned.retry_policy, pinned.timeout, pinned.placement),
            Ok(None) => (
                retry_policy,
                loaded_task.as_ref().and_then(|task| task.timeout()),
                loaded_task
                    .as_ref()
                    .map(|task| task.placement())
                    .unwrap_or_default(),
            ),
            Err(e) => {
                let message = format!(
                    "settings of task `{}` in version {} could not be read: {}",
                    event.task_name, package.version, e
                );
                return Err(self.fail(run, &retry_policy, message).await);
            }
        };
        let time_limit = self.time_limits.limit_for(own_limit);
        if let Some(asked) = time_limit.capped_from {
            warn!(
                task = %event.task_name,
                asked_s = asked.as_secs(),
                max_s = time_limit.seconds,
                "fleet: the task's time limit is above the server maximum; \
                 the maximum applies"
            );
        }
        Ok(PinnedTask {
            namespace,
            loaded_task,
            package,
            primary_target,
            retry_policy,
            placement,
            time_limit,
            task_tenant,
        })
    }

    /// The agent targets that can run the package. `None`: each target can.
    ///
    /// CLOACINA-T-0780: an interpreted package runs on each target. A
    /// compiled package runs only where a cdylib exists: the primary build
    /// and the builds for other targets. CLOACINA-T-1048: a Python package
    /// with vendored native wheels records the platforms of the wheels. It
    /// runs only on an agent of one of them. A pure Python package records
    /// none.
    ///
    /// The selection uses this list. Thus an agent never gets a package that
    /// it has no cdylib for, and it does not refuse the packet. An agent of
    /// another target is not eligible: the task waits for an agent that is.
    async fn runnable_triples(&self, pinned: &PinnedTask) -> Option<Vec<String>> {
        if pinned.interpreted() {
            return pinned.package.python_platforms.clone();
        }
        let mut triples = self
            .dal
            .workflow_packages()
            .get_artifact_triples_for_package(
                &pinned.namespace.package_name,
                &pinned.package.version,
            )
            .await
            .unwrap_or_default();
        triples.push(pinned.primary_target.clone());
        Some(triples)
    }

    /// Selects a live agent for the task and writes the placement on the task
    /// row (CLOACINA-T-1027).
    ///
    /// An agent is eligible when all of these are true:
    ///
    /// - it is in the tenant and the pool of the task;
    /// - it loads the plugin interface of the package;
    /// - it can run the package;
    /// - it has room for the task.
    ///
    /// Of the eligible agents, [`select_fleet_agent`] takes the agent with the
    /// least free memory, then the most free slots, then the lowest agent id. An agent gets only work
    /// of its tenant (REQ-008).
    ///
    /// The roster comes from the database (CLOACINA-T-0916). Thus an agent of
    /// each replica is eligible. The work packet goes through the delivery
    /// outbox, and the replica that holds the WebSocket of the agent pushes
    /// it.
    ///
    /// The in-flight load of each agent is the sum of the task rows placed on
    /// it, from the database. Thus each replica uses the same load. The
    /// placement guard holds from the read of the load to the check after the
    /// write. Thus the tasks that the scheduler dispatches together do not all
    /// select the same room.
    async fn place_on_agent(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        runnable_triples: &Option<Vec<String>>,
    ) -> Result<PlacedAgent, ExecutionResult> {
        let event = run.event;
        let snapshot = match self.agent_registry.live_agents().await {
            Ok(snapshot) => snapshot,
            Err(e) => {
                let message = format!("fleet roster read failed: {}", e);
                return Err(self.fail(run, &pinned.retry_policy, message).await);
            }
        };
        let placing = self.agent_registry.placement_guard().await;
        let in_flight = match self.dal.task_execution().fleet_placements().await {
            Ok(placements) => placements,
            Err(e) => {
                warn!(
                    task_id = %event.task_execution_id,
                    error = %e,
                    "fleet: could not read the tasks in flight; the task waits"
                );
                let why = TaskWaitReason::new(
                    TaskWaitReason::DISPATCH_RETRY,
                    "the server could not read the tasks in flight; it tries again",
                );
                return Err(self.defer_for_capacity(event, &why).await);
            }
        };
        // The row of this task is not on an agent yet.
        let others: Vec<_> = in_flight
            .into_iter()
            .filter(|p| p.task_id != event.task_execution_id)
            .collect();
        let load = fleet_load(&snapshot, &others);
        // CLOACINA-T-1086: a Rust package goes only to an agent that loads
        // its plugin interface version.
        let loading = crate::agent_registry::agents_loading(
            &snapshot,
            pinned.package.plugin_interface_version,
        );
        let demand = pinned.demand();
        let Some(agent) = select_fleet_agent(
            &loading,
            &pinned.task_tenant,
            runnable_triples,
            &demand,
            &load,
        ) else {
            return Err(self
                .wait_for_an_agent(run, pinned, &snapshot, runnable_triples)
                .await);
        };
        self.write_placement(event, &agent.agent_id, &demand)
            .await?;
        if self.lost_the_race(&snapshot, agent).await {
            return Err(self.withdraw_placement(event, &agent.agent_id).await);
        }
        drop(placing);
        Ok(PlacedAgent {
            agent_id: agent.agent_id.clone(),
            tenant_id: agent.tenant_id.clone(),
            target_triple: agent.target_triple.clone(),
        })
    }

    /// No agent is eligible for the task. The task row records why it waits
    /// (CLOACINA-T-1148), and the task waits with its attempt kept
    /// (CLOACINA-T-1012).
    ///
    /// CLOACINA-T-1085: see
    /// [`fail_for_plugin_interface`](Self::fail_for_plugin_interface).
    async fn wait_for_an_agent(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        snapshot: &[FleetAgent],
        runnable_triples: &Option<Vec<String>>,
    ) -> ExecutionResult {
        let event = run.event;
        let package_interface = pinned.package.plugin_interface_version;
        let demand = pinned.demand();
        let reason = crate::agent_registry::wait_reason(
            snapshot,
            &pinned.task_tenant,
            runnable_triples,
            &demand,
            package_interface,
        );
        if reason.code == TaskWaitReason::PLUGIN_INTERFACE {
            if let Some(failed) = self.fail_for_plugin_interface(run, pinned, &reason).await {
                return failed;
            }
            info!(
                task_id = %event.task_execution_id,
                "fleet: the task waits: {}", reason.message
            );
        } else {
            debug!(
                task_id = %event.task_execution_id,
                tenant = ?pinned.task_tenant,
                pool = demand.pool,
                cpu_millis = ?demand.cpu_millis,
                memory_bytes = ?demand.memory_bytes,
                code = %reason.code,
                "fleet: no agent selected for the task: {}", reason.message
            );
        }
        self.defer_for_capacity(event, &reason).await
    }

    /// CLOACINA-T-1085: a package of another plugin interface than the
    /// interface of this server, with no live agent of its interface, fails at
    /// once. The error gives the reason and the next step, and the task gets
    /// no retry. `None`: the task waits for an agent.
    async fn fail_for_plugin_interface(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        reason: &TaskWaitReason,
    ) -> Option<ExecutionResult> {
        let message = crate::agent_registry::fails_at_once_reason(
            &reason.message,
            pinned.package.plugin_interface_version,
            pinned.package.needs_new_build.as_deref(),
        )?;
        warn!(
            task_id = %run.event.task_execution_id,
            package = %pinned.namespace.package_name,
            "fleet: the task fails: {message}"
        );
        let no_retries = RetryPolicy {
            max_attempts: 0,
            ..pinned.retry_policy.clone()
        };
        Some(self.fail(run, &no_retries, message).await)
    }

    /// Writes the placement of the task on `agent_id`, under the claim of
    /// this executor. `Err` when the claim moved (a skip) or the write failed
    /// (the task waits).
    async fn write_placement(
        &self,
        event: &TaskReadyEvent,
        agent_id: &str,
        demand: &TaskDemand<'_>,
    ) -> Result<(), ExecutionResult> {
        match self
            .dal
            .task_execution()
            .place_on_fleet_agent(
                event.task_execution_id,
                self.instance_id,
                agent_id,
                demand.cpu_millis,
                demand.memory_bytes,
            )
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                debug!(
                    task_id = %event.task_execution_id,
                    "fleet: the claim moved before the placement; not dispatching"
                );
                Err(ExecutionResult::skipped(event.task_execution_id))
            }
            Err(e) => {
                warn!(
                    task_id = %event.task_execution_id,
                    error = %e,
                    "fleet: could not write the placement; the task waits"
                );
                let why = TaskWaitReason::new(
                    TaskWaitReason::DISPATCH_RETRY,
                    "the server could not write the placement; it tries again",
                );
                Err(self.defer_for_capacity(event, &why).await)
            }
        }
    }

    /// CLOACINA-T-1027, the race rule: after the write of the placement, read
    /// the load of the agent again. When the placements on the agent are more
    /// than it can hold, another replica placed a task on the same room at
    /// the same time. The replica that wrote second always sees the first.
    /// When both wrote before either read, both withdraw and try again. When
    /// the read fails, the result is `true`: the executor does not send a
    /// task that can be too large for the agent.
    async fn lost_the_race(&self, snapshot: &[FleetAgent], agent: &FleetAgent) -> bool {
        match self.dal.task_execution().fleet_placements().await {
            Ok(now_placed) => fleet_load(snapshot, &now_placed)
                .get(&agent.agent_id)
                .is_some_and(|agent_load| over_committed(agent, agent_load)),
            Err(_) => true,
        }
    }

    /// Takes back the placement of a task that lost the race for the room on
    /// `agent_id`. The task waits with its attempt kept.
    async fn withdraw_placement(&self, event: &TaskReadyEvent, agent_id: &str) -> ExecutionResult {
        if let Err(e) = self
            .dal
            .task_execution()
            .clear_fleet_placement(event.task_execution_id)
            .await
        {
            warn!(
                task_id = %event.task_execution_id,
                error = %e,
                "fleet: could not take the placement back; it ends with the claim"
            );
        }
        debug!(
            task_id = %event.task_execution_id,
            agent_id = %agent_id,
            "fleet: another dispatch took the room on the agent; the task waits"
        );
        let why = TaskWaitReason::new(
            TaskWaitReason::NO_CAPACITY,
            format!(
                "another dispatch took the last room on agent {agent_id}; \
                 the task tries again"
            ),
        );
        self.defer_for_capacity(event, &why).await
    }

    /// Makes the input context of the task: the merged context of its
    /// dependencies, from the shared [`TaskContextBuilder`]. Thus the agent
    /// gets the same input context as a run in the thread executor
    /// (CLOACINA-T-0633).
    ///
    /// CLOACINA-T-1137: the dependencies are those of the pinned version,
    /// from the task list on its row. A row with no task list uses the loaded
    /// task. CLOACINA-T-1047: an input context above the size limit goes to
    /// the result handler as itself, so the task gets no retry for it.
    async fn build_input_context(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
    ) -> Result<serde_json::Value, ExecutionResult> {
        let event = run.event;
        let retry_policy = &pinned.retry_policy;
        let pinned_dependencies = match self
            .dal
            .workflow_packages()
            .task_dependencies_in_version(pinned.package.package_id, &pinned.namespace)
            .await
        {
            Ok(deps) => deps,
            Err(e) => {
                let message = format!(
                    "dependencies of task `{}` in version {} could not be read: {}",
                    event.task_name, pinned.package.version, e
                );
                return Err(self.fail(run, retry_policy, message).await);
            }
        };
        let dependencies: Vec<TaskNamespace> =
            match (pinned_dependencies, pinned.loaded_task.as_ref()) {
                (Some(deps), _) => deps,
                (None, Some(task)) => task.dependencies().to_vec(),
                (None, None) => {
                    let message = format!(
                        "task `{}` not loaded in server runtime — cannot resolve \
                                 dependency context for fleet dispatch",
                        event.task_name
                    );
                    return Err(self.fail(run, retry_policy, message).await);
                }
            };
        match self
            .context_builder
            .build(&run.claimed_task, &dependencies)
            .await
        {
            Ok(context) => Ok(context_to_json(&context)),
            Err(e @ ExecutorError::ContextTooLarge { .. }) => Err(self
                .result_handler
                .handle_outcome(
                    event,
                    &run.claimed_task,
                    Err(e),
                    retry_policy,
                    run.start.elapsed(),
                )
                .await),
            Err(e) => {
                let message = format!("dependency context build failed: {}", e);
                Err(self.fail(run, retry_policy, message).await)
            }
        }
    }

    /// The artifact that the agent fetches (CLOACINA-T-0780).
    ///
    /// An interpreted package runs on the agent through its interpreter, on
    /// each target. Its artifact has the target of the agent, so that the
    /// guard of the agent accepts it. A compiled package gets the cdylib for
    /// the target of the agent when one exists. Else it gets the primary
    /// build. The selection made sure that the agent can run it.
    async fn artifact_for_agent(&self, pinned: &PinnedTask, agent_triple: &str) -> ArtifactRef {
        let (digest, build_target_triple) = if pinned.interpreted() {
            (
                pinned.package.content_hash.clone(),
                agent_triple.to_string(),
            )
        } else {
            match self
                .dal
                .workflow_packages()
                .get_artifact_digest_for_target(
                    &pinned.namespace.package_name,
                    &pinned.package.version,
                    agent_triple,
                )
                .await
            {
                Ok(Some(arch_digest)) => {
                    tracing::debug!(
                        package = %pinned.namespace.package_name,
                        triple = %agent_triple,
                        digest = %arch_digest,
                        "fleet: dispatching per-target artifact (CLOACI-T-0780)"
                    );
                    (arch_digest, agent_triple.to_string())
                }
                _ => (
                    pinned.package.content_hash.clone(),
                    pinned.primary_target.clone(),
                ),
            }
        };
        ArtifactRef {
            fetch_url: format!("/v1/agent/artifact/{}", digest),
            digest,
            build_target_triple,
        }
    }

    /// The secrets of the work packet (CLOACINA-T-0861).
    ///
    /// The task names its secrets with `$secret` in its context
    /// (CLOACINA-T-0859). CLOACINA-T-1081: the task gets only the secrets
    /// that its package declares, through the bindings of the run. A name
    /// outside that grant fails the attempt, and the executor resolves
    /// nothing for it.
    ///
    /// CLOACINA-T-1518: a workflow secret goes only to a task of a package
    /// that the tenants file names for it. It goes as a name in the packet,
    /// and the agent reads its value from the mount. The other names are the
    /// stored secrets. The executor HPKE-wraps them to one one-time key of the
    /// agent. There is no plain-text path, and the executor never uses a key
    /// again. When the agent
    /// has no key, the task waits with its attempt kept (CLOACINA-T-1172).
    async fn secrets_for_packet(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        agent_id: &str,
        context: &serde_json::Value,
    ) -> Result<PacketSecrets, ExecutionResult> {
        let namespace = &pinned.namespace;
        let retry_policy = &pinned.retry_policy;
        let secret_names = secret_ref_names(context);
        let grant = SecretGrant::from_declaration(
            &namespace.package_name,
            Some(&pinned.package.version),
            pinned.package.declared_secrets.as_deref(),
            &secret_bindings(context),
        );
        if let Some(refused) = secret_names.iter().find(|name| !grant.permits(name)) {
            let message = grant.refusal_message(refused);
            return Err(self
                .refuse_secret(run, pinned, refused.clone(), message)
                .await);
        }
        let workflow_secrets = match self.workflow_secrets_of(&secret_names, &grant).await {
            Ok(rows) => rows,
            Err(e) => {
                let message = format!("fleet secret delivery failed: {e}");
                return Err(self.fail(run, retry_policy, message).await);
            }
        };
        let (secret_names, workflow_refs) = match split_workflow_secrets(
            &namespace.package_name,
            &secret_names,
            &grant,
            &workflow_secrets,
        ) {
            Ok(split) => split,
            Err((refused, message)) => {
                return Err(self.refuse_secret(run, pinned, refused, message).await);
            }
        };
        if secret_names.is_empty() {
            return Ok(PacketSecrets {
                wrapped: Vec::new(),
                key_id: None,
                workflow_refs,
            });
        }
        match self
            .wrap_task_secrets(
                namespace,
                agent_id,
                &run.event.task_execution_id.0.to_string(),
                &secret_names,
                &grant,
            )
            .await
        {
            Ok((wrapped, key_id)) => Ok(PacketSecrets {
                wrapped,
                key_id,
                workflow_refs,
            }),
            Err(SecretWrapError::Wait(why)) => {
                Err(self.defer_for_secret_keys(run.event, &why).await)
            }
            Err(SecretWrapError::Failed(msg)) => {
                let message = format!("fleet secret delivery failed: {msg}");
                Err(self.fail(run, retry_policy, message).await)
            }
        }
    }

    /// Records the refusal of `secret` and fails the attempt.
    async fn refuse_secret(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        secret: String,
        message: String,
    ) -> ExecutionResult {
        let event = run.event;
        record_secret_refusal(&SecretRefusal {
            tenant: pinned.namespace.tenant_id.clone(),
            package: pinned.namespace.package_name.clone(),
            version: Some(pinned.package.version.clone()),
            task: event.task_name.clone(),
            workflow_execution_id: event.workflow_execution_id.to_string(),
            task_execution_id: event.task_execution_id.to_string(),
            secret,
            path: "fleet",
            message: message.clone(),
        })
        .await;
        let message = format!("fleet secret delivery refused: secret not granted: {message}");
        self.fail(run, &pinned.retry_policy, message).await
    }

    /// Registers the wait for the report, then puts the work packet in the
    /// delivery outbox and wakes the relay (CLOACINA-A-0016). Returns the wait
    /// and the id of the outbox row.
    ///
    /// The function registers the wait first, so that the report of a fast
    /// agent always finds it. CLOACINA-T-1050: the wait knows the tenant and the
    /// agent of the packet, so only a report from them resolves it. The
    /// outbox row is the record of where the packet goes. When the server
    /// evicts the agent, the row goes to another agent, and the wait reads it to accept
    /// the report of that agent. A failed enqueue cancels the wait and fails
    /// the attempt.
    async fn send_work_packet(
        &self,
        run: &Dispatch<'_>,
        retry_policy: &RetryPolicy,
        agent: &PlacedAgent,
        dispatch_id: &str,
        payload: Vec<u8>,
    ) -> Result<(tokio::sync::oneshot::Receiver<AgentResultRequest>, i64), ExecutionResult> {
        let task_execution_id = run.event.task_execution_id;
        let rx = self.coordinator.register_dispatch(
            task_execution_id,
            cloacina::security::ownership::DispatchTarget {
                tenant_id: agent.tenant_id.clone(),
                agent_id: agent.agent_id.clone(),
                dispatch_id: Some(dispatch_id.to_string()),
            },
        );
        let row = NewDeliveryOutbox {
            recipient: format!("{}{}", AGENT_RECIPIENT_PREFIX, agent.agent_id),
            kind: WORK_PACKET_KIND.to_string(),
            tenant_id: agent.tenant_id.clone(),
            payload,
        };
        let packet_row_id = match self.outbox_dal.delivery_outbox().enqueue(row).await {
            Ok(row) => {
                self.coordinator.packet_enqueued(task_execution_id, row.id);
                row.id
            }
            Err(e) => {
                self.coordinator.cancel(task_execution_id);
                warn!(
                    task_id = %task_execution_id,
                    agent_id = %agent.agent_id,
                    error = %e,
                    "fleet: delivery_outbox enqueue failed"
                );
                let message = format!("delivery_outbox enqueue: {}", e);
                return Err(self.fail(run, retry_policy, message).await);
            }
        };
        self.delivery_wake.wake();
        Ok((rx, packet_row_id))
    }

    /// Stamps the start of the task and records the open dispatch on the task
    /// row (CLOACINA-A-0023 rule 5). Returns the `waiting_since` and the
    /// `artifact_fetch_wait_since` of the row before the start.
    ///
    /// The start is the moment that the packet goes to one agent. The agent
    /// has no database, and the claim records only the owner. Without this
    /// stamp, the timeline of the task has no start.
    ///
    /// CLOACINA-T-1043: the stamp moves the task to `Running` and clears
    /// `waiting_since`. Thus the function reads the wait first: when the agent refuses
    /// the packet as full, the start is undone and the wait goes back.
    /// CLOACINA-T-1064: the same read gives the time of the first refused
    /// artifact fetch of this attempt. A failed read gives `None` for both.
    async fn record_open_dispatch(
        &self,
        event: &TaskReadyEvent,
        dispatch_id: &str,
    ) -> (Option<UniversalTimestamp>, Option<UniversalTimestamp>) {
        let waits = match self
            .dal
            .task_execution()
            .get_by_id(event.task_execution_id)
            .await
        {
            Ok(task) => (task.waiting_since, task.artifact_fetch_wait_since),
            Err(e) => {
                debug!(
                    task_id = %event.task_execution_id,
                    error = %e,
                    "fleet: could not read the task's wait before the start"
                );
                (None, None)
            }
        };
        self.stamp_start(event, dispatch_id).await;
        waits
    }

    /// Stamps the start. CLOACINA-T-1084: the same write records the dispatch
    /// on the task row, so that another replica can take over the wait when
    /// this replica stops. The coordinator knows the packet row here, unless
    /// the agent already reported and ended the wait. A dropped write leaves
    /// the dispatch with no record: the function tries the write 5 times
    /// before it gives up and logs it.
    async fn stamp_start(&self, event: &TaskReadyEvent, dispatch_id: &str) {
        let mut tries = 0;
        loop {
            tries += 1;
            let started = match self.coordinator.packet_row(event.task_execution_id) {
                Some(packet_row_id) => self
                    .dal
                    .task_execution()
                    .mark_started_in_fleet_dispatch(
                        event.task_execution_id,
                        self.instance_id,
                        dispatch_id,
                        packet_row_id,
                    )
                    .await
                    .map(|_| ()),
                None => {
                    self.dal
                        .task_execution()
                        .mark_started(event.task_execution_id)
                        .await
                }
            };
            match started {
                Ok(()) => break,
                Err(e) if tries < 5 => {
                    debug!(
                        task_id = %event.task_execution_id,
                        error = %e,
                        tries,
                        "fleet: could not stamp the start; trying again"
                    );
                    tokio::time::sleep(Duration::from_millis(100 * tries)).await;
                }
                Err(e) => {
                    warn!(
                        task_id = %event.task_execution_id,
                        error = %e,
                        "fleet: failed to stamp task started_at"
                    );
                    break;
                }
            }
        }
    }

    /// Waits for the report of the agent: the time limit of the task plus a
    /// short grace (CLOACINA-T-1014).
    ///
    /// At the end of the wait, the server gives up on the dispatch. It sends
    /// the cancel to the agent that has the packet (CLOACINA-A-0021 rule 6).
    /// CLOACINA-T-1251: the wait then continues while the agent still holds
    /// the packet. Such a packet has a result that the agent could not
    /// deliver yet. With no report at the end, the attempt timed out. When the
    /// coordinator cancels the wait (for example at shutdown), the attempt
    /// fails.
    async fn await_report(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        agent: &PlacedAgent,
        dispatch_id: &str,
        packet_row_id: i64,
        mut rx: tokio::sync::oneshot::Receiver<AgentResultRequest>,
    ) -> Result<AgentResultRequest, ExecutionResult> {
        let event = run.event;
        let result_wait = pinned.time_limit.result_wait();
        let waited = match tokio::time::timeout(result_wait, &mut rx).await {
            Ok(got) => Some(got),
            Err(_) => {
                warn!(
                    task_id = %event.task_execution_id,
                    agent_id = %agent.agent_id,
                    elapsed_s = ?result_wait.as_secs(),
                    "fleet: agent result wait exceeded server-side timeout"
                );
                self.cancel_dispatch(
                    event.task_execution_id,
                    Some(packet_row_id),
                    &agent.agent_id,
                    agent.tenant_id.clone(),
                    dispatch_id,
                    "the server's wait for the result ended",
                )
                .await;
                self.wait_on_held_packet(event.task_execution_id, Some(packet_row_id), &mut rx)
                    .await
            }
        };
        match waited {
            Some(Ok(report)) => Ok(report),
            Some(Err(_)) => {
                warn!(
                    task_id = %event.task_execution_id,
                    "fleet: result rendezvous canceled before agent reported"
                );
                let message = "fleet result rendezvous canceled".to_string();
                Err(self.fail(run, &pinned.retry_policy, message).await)
            }
            None => {
                // Cancel the wait, so that a later report is an orphan and
                // is dropped.
                self.coordinator.cancel(event.task_execution_id);
                Err(self
                    .result_handler
                    .handle_outcome(
                        event,
                        &run.claimed_task,
                        Err(ExecutorError::TaskTimeout),
                        &pinned.retry_policy,
                        run.start.elapsed(),
                    )
                    .await)
            }
        }
    }
}

/// The work packet of one dispatch (CLOACINA-T-0633 Tier B).
fn work_packet(
    event: &TaskReadyEvent,
    pinned: &PinnedTask,
    agent: &PlacedAgent,
    dispatch_id: &str,
    context: serde_json::Value,
    artifact: ArtifactRef,
    secrets: PacketSecrets,
) -> WorkPacket {
    let demand = pinned.demand();
    WorkPacket {
        protocol_version: AGENT_PROTOCOL_VERSION,
        task_execution_id: event.task_execution_id.0.to_string(),
        workflow_execution_id: event.workflow_execution_id.0.to_string(),
        task_name: event.task_name.clone(),
        attempt: event.attempt,
        context,
        artifact,
        // CLOACINA-T-1014: the limit of the task or the server default, not
        // above the server maximum. The agent enforces it.
        timeout_seconds: pinned.time_limit.seconds,
        tenant_id: agent.tenant_id.clone(),
        language: Some(pinned.package.language.clone()),
        // CLOACINA-T-0861: the agent unwraps the secrets one time with the
        // key that `secret_key_id` names, then discards the key. Both are
        // empty when the task names no stored secret.
        wrapped_secrets: secrets.wrapped,
        secret_key_id: secrets.key_id,
        workflow_secret_refs: secrets.workflow_refs,
        dispatch_id: Some(dispatch_id.to_string()),
        // CLOACINA-T-1027: the pool and the requests of the placement, and
        // the inline mark. The agent does not limit the task by them.
        pool: pinned.placement.pool.clone(),
        cpu_millis: demand.cpu_millis,
        memory_bytes: demand.memory_bytes,
        inline: pinned.placement.inline,
        // CLOACINA-T-1091: the end of the output that the agent keeps.
        output_max_bytes: Some(crate::task_output::max_bytes()),
    }
}

#[async_trait]
impl TaskExecutor for FleetExecutor {
    /// Sends one task to a fleet agent, waits for the report of the agent,
    /// and writes the result through the shared [`TaskResultHandler`].
    ///
    /// The steps, in this order:
    ///
    /// 1. `claim_task`: take the claim on the task row.
    /// 2. `resolve_pinned_task`: read the task in the package version that
    ///    the execution pins.
    /// 3. `place_on_agent`: select an agent and write the placement on the
    ///    task row.
    /// 4. `build_input_context`, `artifact_for_agent` and
    ///    `secrets_for_packet`: make the parts of the work packet.
    /// 5. `send_work_packet`: register the wait for the report, then put the
    ///    packet in the outbox.
    /// 6. `record_open_dispatch`: stamp the start and record the dispatch on
    ///    the task row.
    /// 7. `await_report`: wait for the report.
    /// 8. `reconcile_report`: write the result.
    /// 9. `release_claim`: release the claim.
    ///
    /// # Invariants
    ///
    /// - No work packet goes to an agent without the claim of this executor
    ///   on the task row (CLOACINA-A-0017 rule 3).
    /// - Only the report of this dispatch ends the wait. The report must have
    ///   the dispatch id of the packet (CLOACINA-A-0016 rule 4). It must come
    ///   from the tenant and the agent of the packet.
    /// - The executor registers the wait for the report before the packet
    ///   goes into the outbox. Thus the report of a fast agent always finds its wait.
    /// - A result changes the task row only while this executor holds the
    ///   claim (CLOACINA-A-0017 rule 2).
    /// - A wait for an agent, for room on an agent, or for a secret key uses
    ///   no retry attempt. The task stays `Ready`, and the task row records
    ///   why it waits.
    /// - A failure before the packet goes through the shared result handler,
    ///   as in the thread executor.
    /// - When the wait for the report ends with no report, the server sends a
    ///   cancel to the agent that has the packet (CLOACINA-A-0021 rule 6).
    /// - The executor releases its claim on each exit after step 1. It
    ///   releases only its own claim (CLOACINA-A-0023).
    ///
    /// # Errors
    ///
    /// The function returns `Err` only when it cannot serialize the work
    /// packet. Each other problem gives `Ok`. That is a skip when the
    /// executor does not get the claim or the task waits. Else it is the
    /// result that the result handler wrote.
    ///
    /// # Locking
    ///
    /// - The claim on the task row: this executor holds it from step 1 to
    ///   step 9. A heartbeat renews it each
    ///   `FLEET_CLAIM_HEARTBEAT_INTERVAL`. The heartbeat stops when the
    ///   function returns, and when the caller drops its future. A dropped
    ///   future does not release the claim. Then the stale-claim sweeper or a
    ///   takeover gets the task (CLOACINA-A-0023 rule 6).
    /// - The placement guard of the agent registry: a lock in this process.
    ///   Step 3 holds it from the read of the tasks in flight to the check
    ///   after the write of the placement. Thus the placements of this
    ///   process go one at a time. The check after the write is for the
    ///   placements of other replicas.
    /// - The admission turn of the event: the executor releases it after step
    ///   3. Then the next dispatch of the scheduler pass can start its
    ///   placement.
    async fn execute(&self, event: TaskReadyEvent) -> Result<ExecutionResult, DispatchError> {
        let start = Instant::now();
        let task_execution_id = event.task_execution_id;
        if !self.claim_task(task_execution_id).await {
            return Ok(ExecutionResult::skipped(task_execution_id));
        }
        self.mark_workflow_running(&event).await;
        // The heartbeat keeps the stale-claim sweeper (60 s) away while the
        // agent runs the task. The wait for the result is the time limit of
        // the task plus RESULT_WAIT_GRACE.
        let heartbeat =
            spawn_claim_heartbeat(self.dal.clone(), task_execution_id, self.instance_id);
        let result = match self
            .dispatch_under_claim(&Dispatch::new(&event, start))
            .await
        {
            Ok(result) => Ok(result),
            Err(Ended(result)) => result,
        };
        heartbeat.abort();
        self.release_claim(task_execution_id).await;
        result
    }

    fn has_capacity(&self) -> bool {
        // CLOACINA-T-1029: with the autoscaler on, a pool at zero agents
        // starts one for waiting work. The dispatch goes through to the
        // agent selection, which puts the task off for capacity: it waits,
        // keeps its attempt, and its wait is stamped.
        if autoscaled_agents() {
            return true;
        }
        // Sync trait method — served from the replica-local cache of the last
        // DB roster read (refreshed on every roster touch + each sweeper
        // tick). Selection itself always re-reads the DB.
        self.agent_registry
            .cached_agents()
            .iter()
            .any(|a| a.available_capacity > 0)
    }

    fn metrics(&self) -> ExecutorMetrics {
        let snap = self.agent_registry.cached_agents();
        let total_max: u32 = snap.iter().map(|a| a.max_concurrency).sum();
        let total_in_flight: u32 = snap.iter().map(|a| a.in_flight).sum();
        ExecutorMetrics {
            active_tasks: total_in_flight as usize,
            max_concurrent: total_max as usize,
            total_executed: self.result_handler.total_executed(),
            total_failed: self.result_handler.total_failed(),
            avg_duration_ms: self.result_handler.avg_duration_ms(),
        }
    }

    fn name(&self) -> &str {
        &self.name
    }
}

impl FleetExecutor {
    /// The late wait of a task dispatch ([`wait_on_held_packet`]), counted in
    /// `cloacina_fleet_late_report_waits_total`.
    async fn wait_on_held_packet(
        &self,
        task_id: UniversalUuid,
        packet_row_id: Option<i64>,
        rx: &mut tokio::sync::oneshot::Receiver<AgentResultRequest>,
    ) -> Option<Result<AgentResultRequest, tokio::sync::oneshot::error::RecvError>> {
        wait_on_held_packet(
            &self.outbox_dal,
            task_id,
            packet_row_id,
            rx,
            LateWaitOf::Task,
        )
        .await
    }
}

/// What a late wait is for ([`wait_on_held_packet`]): each has its counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LateWaitOf {
    /// A task dispatch: `cloacina_fleet_late_report_waits_total`.
    Task,
}

/// The wait for a report past the result wait, while the agent still holds
/// the packet (CLOACINA-T-1251). Tasks and graph firings (CLOACINA-T-1258) use
/// it. `of` selects the counter of these waits.
///
/// The caller sends the cancel before this wait. A task that still runs on
/// the agent also holds its packet. Thus the cancel must not wait until the
/// agent lets the packet go. On the cancel, the agent stops the task, reports
/// nothing, and acks the row. That ends this wait.
///
/// If the agent still holds the packet after that, the packet is a finished
/// result that it cannot deliver. The server or its database was away, and
/// the agent tries again. A cancel does not stop the delivery of a result.
///
/// The agent holds the packet while its outbox row has no ack and its
/// heartbeat renews the lease of the row (CLOACINA-A-0016). The wait goes on
/// while that is true, up to [`LATE_REPORT_WINDOW`]. A report that arrives is
/// the report of this dispatch: the same wait and the same claim
/// (CLOACINA-A-0017). Its result is the result of the task.
///
/// A read of the row that fails counts as "holds". When the database is away,
/// the server cannot write the end of the task anyway. A lease counts as lost
/// only after [`LATE_REPORT_LEASE_FRESH`] of reads that the database
/// answered. An acked row gets one more step, for a report that comes from
/// another replica. Returns `None` when the wait ends with no report.
// Cognitive complexity 32 (limit 25): CLOACINA-T-1562 splits this function.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn wait_on_held_packet(
    outbox_dal: &cloacina::dal::DAL,
    task_id: UniversalUuid,
    packet_row_id: Option<i64>,
    rx: &mut tokio::sync::oneshot::Receiver<AgentResultRequest>,
    of: LateWaitOf,
) -> Option<Result<AgentResultRequest, tokio::sync::oneshot::error::RecvError>> {
    let row_id = packet_row_id?;
    let ends = Instant::now() + LATE_REPORT_WINDOW;
    let mut stale_since: Option<Instant> = None;
    let mut told = false;
    loop {
        let now = Instant::now();
        if now >= ends {
            warn!(
                task_id = %task_id,
                window_s = LATE_REPORT_WINDOW.as_secs(),
                "fleet: no report in the late window either"
            );
            return None;
        }
        let (holds, last_step) = match outbox_dal.delivery_outbox().get(row_id).await {
            // Never pushed: the agent never had it.
            Ok(Some(row)) if row.acked_at.is_none() && row.delivered_at.is_none() => (false, false),
            Ok(Some(row)) if row.acked_at.is_none() => {
                let fresh = row.delivered_at.is_some_and(|at| {
                    (chrono::Utc::now() - at.0)
                        .to_std()
                        .map_or(true, |age| age < LATE_REPORT_LEASE_FRESH)
                });
                if fresh {
                    stale_since = None;
                    (true, false)
                } else {
                    let since = *stale_since.get_or_insert(now);
                    (now.duration_since(since) < LATE_REPORT_LEASE_FRESH, false)
                }
            }
            Ok(Some(_)) => (true, true),
            Ok(None) => (false, false),
            Err(e) => {
                debug!(
                    task_id = %task_id,
                    error = %e,
                    "fleet: could not read the packet's outbox row; waiting on for the report"
                );
                (true, false)
            }
        };
        if !holds {
            return None;
        }
        if !told && !last_step {
            told = true;
            match of {
                LateWaitOf::Task => {
                    metrics::counter!("cloacina_fleet_late_report_waits_total").increment(1)
                }
            }
            info!(
                task_id = %task_id,
                "fleet: the result wait ended, but the agent still holds the packet; \
                 waiting on for its report"
            );
        }
        let step = LATE_REPORT_POLL.min(ends.saturating_duration_since(now));
        if let Ok(got) = tokio::time::timeout(step, &mut *rx).await {
            return Some(got);
        }
        if last_step {
            return None;
        }
    }
}

impl FleetExecutor {
    /// Takes over the fleet dispatches of this executor's schema whose server
    /// replica stopped (CLOACINA-T-1084).
    ///
    /// A dispatch whose claim heartbeat is older than [`TAKEOVER_STALE_AFTER`]
    /// lost its wait: the replica that held it stopped. Its agent can still run
    /// the task. For each such dispatch:
    ///
    /// - The outbox row of the packet is still open, or the database holds the
    ///   agent's report of this dispatch. This executor then takes the claim with
    ///   a compare and set: of two replicas, one wins. It waits for the report in
    ///   the place of the dispatch, up to the start time plus the task's time
    ///   limit plus the grace. The report then has the same effect as on the first
    ///   wait. [`Takeover::Waiting`] or [`Takeover::StoredReport`].
    /// - Else no report comes. The row goes back to the stale claim sweeper,
    ///   which makes the task `Ready` with its recovery count. The task runs
    ///   again, once. [`Takeover::Lost`].
    ///
    /// The executor reads the outbox row before the stored reports. An agent
    /// stores its report before it acks. Thus an acked row with no stored report
    /// has no report to come. Returns what the executor did, per task.
    ///
    /// The executor takes over only a dispatch that the row records under the
    /// claim that it finds stale (CLOACINA-T-1136). A runner of the previous
    /// release claims and sends a task, but does not write the dispatch columns.
    /// Thus its row can name an older dispatch. The stale claim sweeper recovers
    /// that row.
    ///
    /// The executor does not take over a dispatch that it still waits for
    /// (CLOACINA-T-1349). It renews the claim heartbeat of that dispatch.
    ///
    /// After a database outage (CLOACINA-T-1349): while the database is away,
    /// no replica writes a claim heartbeat. Thus, when the database comes back,
    /// the heartbeat of each dispatch in flight is old. A pass that fails on the
    /// database starts an outage. The first pass that reads the database again
    /// starts a hold of [`TAKEOVER_STALE_AFTER`].
    ///
    /// No takeover occurs until the hold ends. Thus the replica that still waits
    /// for a dispatch renews its claim heartbeat first. A failure during the
    /// hold starts the outage again. The dispatch of a replica that stopped
    /// during the outage gets a takeover one hold later.
    // Cognitive complexity 29 (limit 25): CLOACINA-T-1562 splits this function.
    #[allow(clippy::cognitive_complexity)]
    pub async fn take_over_stale_dispatches(self: &Arc<Self>) -> Vec<(UniversalUuid, Takeover)> {
        let hold = *self.takeover_hold.lock().unwrap_or_else(|e| e.into_inner());
        let stale = match self
            .dal
            .task_execution()
            .find_stale_fleet_dispatches(TAKEOVER_STALE_AFTER)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                self.set_takeover_hold(TakeoverHold::Outage);
                warn!(error = %e, "fleet: could not read the dispatches whose replica stopped");
                return Vec::new();
            }
        };
        if hold != TakeoverHold::Off {
            let until = match hold {
                TakeoverHold::Until(until) => until,
                _ => {
                    info!(
                        hold_s = self.takeover_hold_for.as_secs(),
                        "fleet: the database is back; no dispatch is taken over until the \
                         hold ends"
                    );
                    Instant::now() + self.takeover_hold_for
                }
            };
            if Instant::now() < until {
                self.set_takeover_hold(TakeoverHold::Until(until));
                return Vec::new();
            }
            self.set_takeover_hold(TakeoverHold::Off);
        }
        let mut done = Vec::new();
        for task in stale {
            let task_id = task.id;
            match self.take_over(task).await {
                Ok(Some(how)) => {
                    metrics::counter!(
                        "cloacina_fleet_dispatches_taken_over_total",
                        "outcome" => how.as_str()
                    )
                    .increment(1);
                    done.push((task_id, how));
                }
                Ok(None) => {}
                Err(e) => {
                    // A database error: hold as after an outage.
                    self.set_takeover_hold(TakeoverHold::Outage);
                    warn!(
                        task_id = %task_id,
                        error = %e,
                        "fleet: could not take over a dispatch whose replica stopped; the next \
                         pass tries again"
                    );
                }
            }
        }
        done
    }

    /// Take over one stale dispatch. `Ok(None)`: another replica was first,
    /// or the runner came back.
    // Cognitive complexity 28 (limit 25): CLOACINA-T-1562 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn take_over(
        self: &Arc<Self>,
        task: cloacina::models::task_execution::TaskExecution,
    ) -> Result<Option<Takeover>, String> {
        let (Some(old_runner), Some(dispatch_id)) =
            (task.claimed_by, task.fleet_dispatch_id.clone())
        else {
            return Ok(None);
        };
        // CLOACINA-T-1349: this executor's own dispatch, whose wait is still
        // live here. Its heartbeat is old only because it could not be
        // written (a database outage, a stall): renew it, do not take over.
        if old_runner == self.instance_id && self.coordinator.is_waiting_for(task.id, &dispatch_id)
        {
            let renewed = self
                .dal
                .task_execution()
                .heartbeat(task.id, self.instance_id)
                .await
                .map_err(|e| format!("renew the claim heartbeat: {e}"))?;
            debug!(
                task_id = %task.id,
                dispatch_id = %dispatch_id,
                renewed = matches!(
                    renewed,
                    cloacina::dal::unified::task_execution::HeartbeatResult::Ok
                ),
                "fleet: this replica still waits for the dispatch; claim heartbeat renewed"
            );
            return Ok(None);
        }
        let namespace = cloacina::parse_namespace(&task.task_name).ok();
        let how = match (&namespace, &task.fleet_agent_id) {
            (Some(_), Some(_)) => self.judge_stale_dispatch(&task, &dispatch_id).await?,
            // Not a dispatch this executor can wait for.
            _ => Takeover::Lost,
        };
        let tasks = self.dal.task_execution();
        if how == Takeover::Lost {
            let handed = tasks
                .hand_back_lost_fleet_dispatch(task.id, old_runner, TAKEOVER_STALE_AFTER)
                .await
                .map_err(|e| format!("give the dispatch back to the sweeper: {e}"))?;
            if handed {
                info!(
                    task_id = %task.id,
                    dispatch_id = %dispatch_id,
                    "fleet: the replica of this dispatch stopped and no report comes; the \
                     stale claim sweeper sends the task again"
                );
                return Ok(Some(how));
            }
            return Ok(None);
        }
        let (Some(namespace), Some(agent_id)) = (namespace, task.fleet_agent_id.clone()) else {
            return Ok(None);
        };
        let taken = tasks
            .take_over_stale_claim(task.id, old_runner, self.instance_id, TAKEOVER_STALE_AFTER)
            .await
            .map_err(|e| format!("take the claim: {e}"))?;
        if !taken {
            return Ok(None);
        }
        info!(
            task_id = %task.id,
            agent_id = %agent_id,
            dispatch_id = %dispatch_id,
            stored_report = how == Takeover::StoredReport,
            "fleet: took over the wait of a dispatch whose replica stopped"
        );
        // The wait exists before this returns, so a report that arrives from
        // now on reaches it.
        let rx = self.coordinator.register_dispatch(
            task.id,
            cloacina::security::ownership::DispatchTarget {
                tenant_id: Some(namespace.tenant_id.clone()),
                agent_id: agent_id.clone(),
                dispatch_id: Some(dispatch_id),
            },
        );
        if let Some(row_id) = task.fleet_packet_row_id {
            self.coordinator.packet_enqueued(task.id, row_id);
        }
        let me = self.clone();
        tokio::spawn(async move { me.finish_taken_over(task, namespace, agent_id, rx).await });
        Ok(Some(how))
    }

    /// Whether a report can still come for a stale dispatch.
    async fn judge_stale_dispatch(
        &self,
        task: &cloacina::models::task_execution::TaskExecution,
        dispatch_id: &str,
    ) -> Result<Takeover, String> {
        if let Some(row_id) = task.fleet_packet_row_id {
            let row = self
                .outbox_dal
                .delivery_outbox()
                .get(row_id)
                .await
                .map_err(|e| format!("read the packet row: {e}"))?;
            let acked = cloacina::models::delivery_outbox::DeliveryState::Acked.as_str();
            if row.is_some_and(|row| row.delivery_state != acked) {
                return Ok(Takeover::Waiting);
            }
        }
        let stored = self
            .outbox_dal
            .fleet_result_inbox()
            .list_for(&[task.id])
            .await
            .map_err(|e| format!("read the stored reports: {e}"))?;
        if stored
            .iter()
            .any(|row| row.dispatch_id.as_deref() == Some(dispatch_id))
        {
            Ok(Takeover::StoredReport)
        } else {
            Ok(Takeover::Lost)
        }
    }

    /// The wait of a dispatch that this executor took over from a replica that
    /// stopped. The wait runs under this executor's claim. It ends as the wait of
    /// `execute` does (steps 7 to 9). Then the executor releases the claim.
    // Cognitive complexity 46 (limit 25): CLOACINA-T-1562 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn finish_taken_over(
        self: Arc<Self>,
        task: cloacina::models::task_execution::TaskExecution,
        namespace: TaskNamespace,
        agent_id: String,
        rx: tokio::sync::oneshot::Receiver<AgentResultRequest>,
    ) {
        let task_id = task.id;
        let heartbeat = spawn_claim_heartbeat(self.dal.clone(), task_id, self.instance_id);
        let event = TaskReadyEvent::new(
            task_id,
            task.workflow_execution_id,
            task.task_name.clone(),
            task.attempt,
        );
        let claimed_task = ClaimedTask {
            task_execution_id: task_id,
            workflow_execution_id: task.workflow_execution_id,
            task_name: task.task_name.clone(),
            attempt: task.attempt,
        };
        // CLOACINA-T-1146: the retry policy and time limit of the pinned
        // version, as `execute` reads them; the loaded task when the version
        // has no document for the task, or the read fails.
        let pinned = match self
            .dal
            .workflow_packages()
            .get_execution_pin(task.workflow_execution_id, &namespace.package_name)
            .await
        {
            Ok(Some(pin)) => self
                .dal
                .workflow_packages()
                .task_settings_in_version(pin.package_id.0, &namespace.task_id)
                .await
                .unwrap_or_else(|e| {
                    warn!(
                        task_id = %task_id,
                        error = %e,
                        "fleet: could not read the pinned version's task; the loaded task applies"
                    );
                    None
                }),
            Ok(None) => None,
            Err(e) => {
                warn!(
                    task_id = %task_id,
                    error = %e,
                    "fleet: could not read the version pin; the loaded task applies"
                );
                None
            }
        };
        let loaded_task = self.runtime.get_task(&namespace);
        let (retry_policy, own_limit) = match pinned {
            Some(pinned) => (pinned.retry_policy, pinned.timeout),
            None => (
                loaded_task
                    .as_ref()
                    .map(|t| t.retry_policy())
                    .unwrap_or_default(),
                loaded_task.as_ref().and_then(|t| t.timeout()),
            ),
        };
        let time_limit = self.time_limits.limit_for(own_limit);

        // A report stored before this wait existed.
        if let Err(e) = self.coordinator.collect_stored(&self.outbox_dal).await {
            debug!(
                task_id = %task_id,
                error = %e,
                "fleet: could not read the stored reports; the inbox loop reads them again"
            );
        }

        // The wait ends when the first wait would have: the start plus the
        // task's time limit plus the grace.
        let elapsed = task
            .started_at
            .map(|at| (chrono::Utc::now() - at.0).to_std().unwrap_or_default())
            .unwrap_or_default();
        let start = Instant::now()
            .checked_sub(elapsed)
            .unwrap_or_else(Instant::now);
        let left = time_limit.result_wait().saturating_sub(elapsed);
        let mut rx = rx;
        // At its end the cancel goes to the agent; CLOACINA-T-1251: the wait
        // then goes on while the agent still holds the packet, as in
        // `execute`.
        let waited = match tokio::time::timeout(left, &mut rx).await {
            Ok(got) => Some(got),
            Err(_) => {
                warn!(
                    task_id = %task_id,
                    agent_id = %agent_id,
                    "fleet: agent result wait exceeded server-side timeout (taken over)"
                );
                // CLOACINA-T-1028 with CLOACINA-T-1084: a taken-over wait that
                // ends with no report asks the agent to stop its work, as the
                // first wait does.
                if let Some(dispatch_id) = task.fleet_dispatch_id.as_deref() {
                    self.cancel_dispatch(
                        task_id,
                        task.fleet_packet_row_id,
                        &agent_id,
                        Some(namespace.tenant_id.clone()),
                        dispatch_id,
                        "the server's wait for the result ended",
                    )
                    .await;
                }
                self.wait_on_held_packet(task_id, task.fleet_packet_row_id, &mut rx)
                    .await
            }
        };
        match waited {
            Some(Ok(report)) => {
                self.reconcile_report(
                    &event,
                    &claimed_task,
                    &retry_policy,
                    start,
                    &agent_id,
                    None,
                    task.artifact_fetch_wait_since,
                    report,
                )
                .await;
            }
            Some(Err(_)) => {
                self.reconcile_error(
                    &event,
                    &claimed_task,
                    &retry_policy,
                    start.elapsed(),
                    "fleet result rendezvous canceled".to_string(),
                )
                .await;
            }
            None => {
                // No report in the late window either: the attempt timed out.
                self.coordinator.cancel(task_id);
                self.result_handler
                    .handle_outcome(
                        &event,
                        &claimed_task,
                        Err(ExecutorError::TaskTimeout),
                        &retry_policy,
                        start.elapsed(),
                    )
                    .await;
            }
        }
        drop(heartbeat);
        if let Err(e) = self
            .dal
            .task_execution()
            .release_runner_claim(task_id, self.instance_id)
            .await
        {
            warn!(task_id = %task_id, error = %e, "fleet: release claim failed");
        }
    }

    /// Runs [`take_over_stale_dispatches`](Self::take_over_stale_dispatches) at
    /// start and each [`TAKEOVER_INTERVAL`] (CLOACINA-T-1084). It stops when
    /// `shutdown` becomes `true` or when the executor drops (its runner ended).
    pub fn spawn_takeover_loop(
        self: &Arc<Self>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let executor = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TAKEOVER_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    res = shutdown.changed() => {
                        if res.is_err() || *shutdown.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                let Some(executor) = executor.upgrade() else {
                    break;
                };
                executor.take_over_stale_dispatches().await;
            }
            debug!("fleet: takeover loop stopped");
        })
    }

    /// Maps an agent's report of a dispatch to the task's outcome, and writes it
    /// through the shared result handler (steps 8 and 9 of `execute`).
    ///
    /// Two waits use it: the wait of `execute`, and a wait that this executor
    /// took over from a replica that stopped
    /// ([`take_over_stale_dispatches`](Self::take_over_stale_dispatches),
    /// CLOACINA-T-1084). Thus a report has the same effect on both.
    /// `waiting_before` and `fetch_wait_before` are the values of the task row
    /// before the start. A refusal that puts the task back uses them.
    #[allow(clippy::too_many_arguments)]
    // Cognitive complexity 43 (limit 25): CLOACINA-T-1562 splits this function.
    #[allow(clippy::cognitive_complexity)]
    async fn reconcile_report(
        &self,
        event: &TaskReadyEvent,
        claimed_task: &ClaimedTask,
        retry_policy: &RetryPolicy,
        start: Instant,
        agent_id: &str,
        waiting_before: Option<cloacina::database::universal_types::UniversalTimestamp>,
        fetch_wait_before: Option<cloacina::database::universal_types::UniversalTimestamp>,
        mut result_req: AgentResultRequest,
    ) -> ExecutionResult {
        // ── 8. Map AgentOutcome → Result<Context, ExecutorError>.
        // CLOACINA-T-0780: a refusal is an expected fail-closed reschedule, not a
        // failure — keep its reconcile log quiet (debug), unlike a real failure.
        // CLOACINA-T-1012: `Shutdown` is the agent's "I am full or going
        // away" refusal. The task did not run: wait for capacity, with no
        // use of a retry attempt. CLOACINA-T-1043: the start was stamped
        // in step 6, so the deferral undoes it.
        if matches!(
            result_req.outcome,
            AgentOutcome::Refused {
                reason: cloacina_fleet_protocol::RefusalReason::Shutdown,
                ..
            }
        ) {
            return self.defer_refused_for_capacity(event, waiting_before).await;
        }
        // CLOACINA-T-1064: `ArtifactFetchFailed` is "I could not fetch the
        // package". The task did not run, and the cause can pass (a
        // server that restarts, an artifact still on its way): the task
        // waits and is dispatched again, with no use of a retry attempt.
        // The wait has a limit per attempt, counted from the first such
        // refusal, which the task row records. At or past the limit the
        // refusal is a failed attempt, below, with an error that says so.
        let mut fetch_gave_up_after = None;
        if matches!(
            result_req.outcome,
            AgentOutcome::Refused {
                reason: cloacina_fleet_protocol::RefusalReason::ArtifactFetchFailed,
                ..
            }
        ) {
            metrics::counter!("cloacina_fleet_artifact_fetch_refusals_total").increment(1);
            let now = chrono::Utc::now();
            let since = fetch_wait_before.map(|at| at.0).unwrap_or(now);
            let waited = (now - since).to_std().unwrap_or_default();
            if waited < self.artifact_fetch_wait {
                let delay = artifact_fetch_retry_delay(waited, self.artifact_fetch_wait);
                info!(
                    task_id = %event.task_execution_id,
                    agent_id = %agent_id,
                    waited_s = waited.as_secs(),
                    limit_s = self.artifact_fetch_wait.as_secs(),
                    retry_in_ms = delay.as_millis() as u64,
                    "fleet: the agent could not fetch the package artifact; the task \
                     waits and keeps its attempt"
                );
                return self
                    .defer_refused(
                        event,
                        waiting_before,
                        delay,
                        Some(cloacina::database::universal_types::UniversalTimestamp(
                            since,
                        )),
                        &TaskWaitReason::new(
                            TaskWaitReason::ARTIFACT_FETCH,
                            format!(
                                "the agent could not fetch the package artifact; waited {} s \
                                 of {} s",
                                waited.as_secs(),
                                self.artifact_fetch_wait.as_secs()
                            ),
                        ),
                    )
                    .await;
            }
            warn!(
                task_id = %event.task_execution_id,
                agent_id = %agent_id,
                waited_s = waited.as_secs(),
                limit_s = self.artifact_fetch_wait.as_secs(),
                "fleet: the package artifact could not be fetched within the wait; \
                 the attempt fails"
            );
            fetch_gave_up_after = Some(waited);
        }
        // CLOACINA-T-1091: the end of the attempt's output, stored with the
        // result. The wait of this dispatch took the report, so the rules of
        // CLOACINA-A-0017 accepted it. A store that fails is logged; the
        // result goes on as it is.
        if let Some(output) = result_req.output.take() {
            self.store_attempt_output(claimed_task, output).await;
        }
        let was_refused = matches!(result_req.outcome, AgentOutcome::Refused { .. });
        let outcome: Result<Context<serde_json::Value>, ExecutorError> = match result_req.outcome {
            AgentOutcome::Success { context } => match value_to_context(context) {
                Ok(c) => Ok(c),
                Err(e) => Err(ExecutorError::TaskExecution(TaskError::ExecutionFailed {
                    message: format!("invalid Success.context from agent: {}", e),
                    task_id: event.task_name.clone(),
                    timestamp: chrono::Utc::now(),
                })),
            },
            AgentOutcome::Failure {
                message,
                classification,
                retry_hint,
            } => Err(agent_failure_error(
                &event.task_name,
                &message,
                classification,
                retry_hint,
            )),
            AgentOutcome::Refused { reason, message } => {
                // The other refusals (target-triple mismatch, runtime
                // load failure) and an artifact fetch refusal past its
                // wait. Map onto TaskExecution; the retry policy
                // decides whether to retry.
                let message = match fetch_gave_up_after {
                    Some(waited) => {
                        artifact_fetch_gave_up_message(&message, waited, self.artifact_fetch_wait)
                    }
                    None => format!("agent refused ({:?}): {}", reason, message),
                };
                Err(ExecutorError::TaskExecution(TaskError::ExecutionFailed {
                    message,
                    task_id: event.task_name.clone(),
                    timestamp: chrono::Utc::now(),
                }))
            }
        };

        // ── 9. Reconcile through the shared handler (CLOACINA-T-0630). This is the
        //       whole point of the fleet design: agent and thread paths
        //       converge here so state writes / retry / context-persist are
        //       identical by construction.
        if was_refused {
            tracing::debug!(
                task_id = %event.task_execution_id,
                agent_id = %agent_id,
                "fleet: agent refused; rescheduling (fail-closed guard)"
            );
        } else {
            info!(
                task_id = %event.task_execution_id,
                agent_id = %agent_id,
                ok = outcome.is_ok(),
                "fleet: agent reported; reconciling via shared TaskResultHandler"
            );
        }
        self.result_handler
            .handle_outcome(event, claimed_task, outcome, retry_policy, start.elapsed())
            .await
    }

    /// Stores the output of the attempt in the tenant's schema (CLOACINA-T-1091),
    /// cut to the server's cap. This never fails the task: an error is a warning
    /// that gives only the sizes.
    async fn store_attempt_output(
        &self,
        claimed_task: &ClaimedTask,
        output: cloacina_fleet_protocol::AttemptOutput,
    ) {
        let Some(output) = crate::task_output::cap(Some(output), crate::task_output::max_bytes())
        else {
            return;
        };
        let (kept, total, cut) = (output.text.len(), output.total_bytes, output.cut);
        if let Err(e) = self
            .dal
            .task_execution()
            .record_attempt_output(
                claimed_task.task_execution_id,
                claimed_task.workflow_execution_id,
                claimed_task.attempt,
                output,
            )
            .await
        {
            warn!(
                task_id = %claimed_task.task_execution_id,
                attempt = claimed_task.attempt,
                output_bytes = kept,
                total_bytes = total,
                cut,
                error = %e,
                "fleet: the output of the attempt was not stored; the result is not changed"
            );
        }
    }
}

/// Converts a JSON Object (or Null) into a `Context<serde_json::Value>` for the
/// Success path of the shared `TaskResultHandler`.
fn value_to_context(value: serde_json::Value) -> Result<Context<serde_json::Value>, anyhow::Error> {
    use anyhow::{anyhow, bail};
    let mut ctx = Context::<serde_json::Value>::new();
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                ctx.insert(k.as_str(), v)
                    .map_err(|e| anyhow!("insert {}: {}", k, e))?;
            }
            Ok(ctx)
        }
        serde_json::Value::Null => Ok(ctx),
        other => bail!(
            "AgentOutcome::Success.context must be a JSON object or null, got {}",
            kind_of(&other)
        ),
    }
}

/// Makes a JSON object from a `Context<serde_json::Value>` for the `context`
/// field of the work packet. This is the inverse of `value_to_context`.
fn context_to_json(ctx: &Context<serde_json::Value>) -> serde_json::Value {
    serde_json::Value::Object(
        ctx.data()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

fn kind_of(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

// Agent selection lives in `crate::agent_registry::select_fleet_agent`
// (CLOACINA-T-0916): it operates on the DB-backed live roster shared by this
// executor and the poll dispatcher.

// Silence unused warning on UniversalUuid if later changes drop a use.
const _: fn(UniversalUuid) = |_| {};

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use cloacina_fleet_protocol::host_target_triple;

    // ── CLOACINA-T-1014: time limits ─────────────────────────────────────────

    /// CLOACINA-T-1028: the cancel of a dispatch is a push of its own kind to
    /// the agent, and names the dispatch.
    #[test]
    fn a_cancel_is_a_push_of_its_own_kind_that_names_the_dispatch() {
        let row = cancel_row(
            "agent:agent-a".to_string(),
            Some("acme".to_string()),
            "00000000-0000-0000-0000-000000001028",
            "dispatch-1",
            "the server's wait for the result ended",
        )
        .unwrap();
        assert_eq!(row.recipient, "agent:agent-a");
        assert_eq!(row.kind, "agent_cancel");
        assert_ne!(row.kind, WORK_PACKET_KIND);
        assert_eq!(row.tenant_id.as_deref(), Some("acme"));
        let packet: CancelPacket = serde_json::from_slice(&row.payload).unwrap();
        assert_eq!(packet.dispatch_id, "dispatch-1");
        assert_eq!(
            packet.task_execution_id,
            "00000000-0000-0000-0000-000000001028"
        );
        assert_eq!(packet.protocol_version, AGENT_PROTOCOL_VERSION);
    }

    #[test]
    fn a_task_with_a_ten_minute_limit_gets_ten_minutes_in_the_packet_and_the_wait() {
        let limits = FleetTaskTimeLimits::default();
        let limit = limits.limit_for(Some(Duration::from_secs(600)));
        assert_eq!(limit.seconds, 600, "the packet carries the task's limit");
        assert_eq!(limit.capped_from, None);
        assert_eq!(
            limit.result_wait(),
            Duration::from_secs(600) + RESULT_WAIT_GRACE,
            "the server waits the limit plus the grace, not a fixed 300 s"
        );
    }

    // ── CLOACINA-T-1518: the grant of workflow secrets at dispatch ─────────

    fn workflow_secret(name: &str, packages: &[&str]) -> WorkflowSecretRef {
        WorkflowSecretRef {
            name: name.into(),
            k8s_secret: format!("{name}-k8s"),
            packages: packages.iter().map(|p| p.to_string()).collect(),
            declared: true,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn grant_of(package: &str, declared: &[&str], bindings: &[(&str, &str)]) -> SecretGrant {
        let declared: Vec<String> = declared.iter().map(|d| d.to_string()).collect();
        let bindings = bindings
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        SecretGrant::from_declaration(package, Some("1.0.0"), Some(&declared), &bindings)
    }

    /// Package A, named in the file, gets the workflow secret it declares as
    /// a name in the packet, with no binding and nothing to wrap.
    #[test]
    fn a_package_of_the_list_gets_the_workflow_secret_by_name() {
        let grant = grant_of("orders_etl", &["orders-db"], &[]);
        let split = split_workflow_secrets(
            "orders_etl",
            &[],
            &grant,
            &[workflow_secret("orders-db", &["orders_etl"])],
        );
        assert_eq!(split, Ok((Vec::new(), vec!["orders-db".to_string()])));
    }

    /// Package B declares the name too, but the file does not name B. The
    /// server refuses the dispatch with a text that names the secret and B.
    #[test]
    fn a_package_outside_the_list_is_refused() {
        let grant = grant_of("billing", &["orders-db"], &[]);
        let split = split_workflow_secrets(
            "billing",
            &[],
            &grant,
            &[workflow_secret("orders-db", &["orders_etl"])],
        );
        let (name, message) = split.unwrap_err();
        assert_eq!(name, "orders-db");
        assert!(message.contains("`billing`"), "{message}");
        assert!(message.contains("orders-db"), "{message}");
    }

    /// A run binding `db -> orders-db` reaches the workflow secret, and the
    /// package check applies to it. The server wraps a stored secret beside
    /// it as before.
    #[test]
    fn a_run_binding_to_a_workflow_secret_is_checked_by_package() {
        let names = vec!["orders-db".to_string(), "stored-one".to_string()];
        let permitted = grant_of(
            "orders_etl",
            &["db", "api"],
            &[("db", "orders-db"), ("api", "stored-one")],
        );
        assert_eq!(
            split_workflow_secrets(
                "orders_etl",
                &names,
                &permitted,
                &[workflow_secret("orders-db", &["orders_etl"])],
            ),
            Ok((
                vec!["stored-one".to_string()],
                vec!["orders-db".to_string()]
            ))
        );
        let other = grant_of(
            "billing",
            &["db", "api"],
            &[("db", "orders-db"), ("api", "stored-one")],
        );
        assert_eq!(
            split_workflow_secrets(
                "billing",
                &names,
                &other,
                &[workflow_secret("orders-db", &["orders_etl"])],
            )
            .map_err(|(name, _)| name),
            Err("orders-db".to_string())
        );
    }

    /// With no workflow secret, the stored secrets are as before.
    #[test]
    fn stored_secrets_keep_their_rule() {
        let names = vec!["s3_prod".to_string()];
        let grant = grant_of("orders_etl", &["db"], &[("db", "s3_prod")]);
        assert_eq!(
            split_workflow_secrets("orders_etl", &names, &grant, &[]),
            Ok((names.clone(), Vec::new()))
        );
    }

    #[test]
    fn a_task_with_no_limit_gets_the_server_default() {
        let limits = FleetTaskTimeLimits::from_seconds(120, 3600).unwrap();
        let limit = limits.limit_for(None);
        assert_eq!(limit.seconds, 120);
        assert_eq!(limit.capped_from, None);
        assert_eq!(FleetTaskTimeLimits::default().limit_for(None).seconds, 300);
    }

    #[test]
    fn a_task_limit_above_the_maximum_gets_the_maximum() {
        let limits = FleetTaskTimeLimits::from_seconds(300, 900).unwrap();
        let limit = limits.limit_for(Some(Duration::from_secs(7200)));
        assert_eq!(limit.seconds, 900);
        assert_eq!(limit.capped_from, Some(Duration::from_secs(7200)));
    }

    #[test]
    fn a_part_of_a_second_counts_as_one_second() {
        let limits = FleetTaskTimeLimits::default();
        assert_eq!(
            limits.limit_for(Some(Duration::from_millis(200))).seconds,
            1
        );
        assert_eq!(
            limits.limit_for(Some(Duration::from_millis(1500))).seconds,
            2
        );
    }

    #[test]
    fn bad_time_limit_settings_are_refused() {
        assert!(FleetTaskTimeLimits::from_seconds(0, 10).is_err());
        assert!(FleetTaskTimeLimits::from_seconds(10, 0).is_err());
        assert!(FleetTaskTimeLimits::from_seconds(600, 300).is_err());
        assert!(FleetTaskTimeLimits::from_seconds(300, u32::MAX as u64 + 1).is_err());
        assert_eq!(
            FleetTaskTimeLimits::from_seconds(
                FleetTaskTimeLimits::DEFAULT_SECONDS,
                FleetTaskTimeLimits::DEFAULT_MAX_SECONDS
            )
            .unwrap(),
            FleetTaskTimeLimits::default()
        );
    }

    // ── CLOACINA-T-1014: the agent's error reaches the retry conditions ─────

    /// What the agent reports for a failed task: `TaskError::to_string()`.
    fn agent_message(task_text: &str) -> String {
        TaskError::ExecutionFailed {
            message: task_text.to_string(),
            task_id: "t".to_string(),
            timestamp: chrono::Utc::now(),
        }
        .to_string()
    }

    fn policy(max_attempts: i32, condition: cloacina::retry::RetryCondition) -> RetryPolicy {
        RetryPolicy::builder()
            .max_attempts(max_attempts)
            .retry_condition(condition)
            .build()
    }

    #[test]
    fn an_error_pattern_matches_the_task_text_of_an_agent_failure() {
        use cloacina::retry::RetryCondition;
        let error = agent_failure_error(
            "public::pkg::wf::t",
            &agent_message("upstream said: Rate Limit exceeded"),
            FailureClassification::TaskError,
            None,
        );
        assert!(
            error.to_string().contains("Rate Limit exceeded"),
            "the task's own text is in the error: {error}"
        );
        let matching = policy(
            3,
            RetryCondition::ErrorPattern {
                patterns: vec!["rate limit".to_string()],
            },
        );
        assert!(TaskResultHandler::retry_allowed(&matching, 1, &error));
        let other = policy(
            3,
            RetryCondition::ErrorPattern {
                patterns: vec!["disk full".to_string()],
            },
        );
        assert!(!TaskResultHandler::retry_allowed(&other, 1, &error));
    }

    #[test]
    fn transient_only_reads_the_task_text_of_an_agent_failure() {
        use cloacina::retry::RetryCondition;
        let transient = agent_failure_error(
            "public::pkg::wf::t",
            &agent_message("connection reset by peer"),
            FailureClassification::TaskError,
            None,
        );
        let permanent = agent_failure_error(
            "public::pkg::wf::t",
            &agent_message("invalid input row 7"),
            FailureClassification::TaskError,
            None,
        );
        let p = policy(3, RetryCondition::TransientOnly);
        assert!(TaskResultHandler::retry_allowed(&p, 1, &transient));
        assert!(!TaskResultHandler::retry_allowed(&p, 1, &permanent));
    }

    /// CLOACINA-T-1354: the retry hint of an agent's report reaches the
    /// retry check and the retry delay, as on the in-process executor.
    #[test]
    fn the_retry_hint_of_an_agent_failure_reaches_the_retry_decision() {
        use cloacina::retry::RetryCondition;
        let p = policy(3, RetryCondition::AllErrors);
        let failure = |hint| {
            agent_failure_error(
                "public::pkg::wf::t",
                &agent_message("rate limited (HTTP 429)"),
                FailureClassification::TaskError,
                hint,
            )
        };
        let never = failure(Some(RetryHint::Never));
        assert!(never.to_string().contains("HTTP 429"), "{never}");
        assert!(!TaskResultHandler::retry_allowed(&p, 1, &never));

        let after = failure(Some(RetryHint::After { secs: 120 }));
        assert!(TaskResultHandler::retry_allowed(&p, 1, &after));
        assert_eq!(
            TaskResultHandler::retry_delay(&p, 1, &after),
            Duration::from_secs(120)
        );

        // An old agent sends no hint: the policy alone decides.
        let plain = failure(None);
        assert!(TaskResultHandler::retry_allowed(&p, 1, &plain));
        assert!(TaskResultHandler::retry_delay(&p, 1, &plain) < Duration::from_secs(120));
    }

    #[test]
    fn a_timeout_on_the_agent_is_a_task_timeout() {
        use cloacina::retry::RetryCondition;
        let error = agent_failure_error(
            "public::pkg::wf::t",
            "task exceeded timeout of 600s",
            FailureClassification::Timeout,
            None,
        );
        assert!(matches!(error, ExecutorError::TaskTimeout));
        assert!(TaskResultHandler::retry_allowed(
            &policy(3, RetryCondition::TransientOnly),
            1,
            &error
        ));
    }

    // ── CLOACINA-T-1014: the task's retry policy decides, not the default ───

    #[test]
    fn retry_attempts_zero_gives_one_attempt() {
        use cloacina::retry::RetryCondition;
        let error = agent_failure_error(
            "public::pkg::wf::t",
            &agent_message("boom"),
            FailureClassification::TaskError,
            None,
        );
        // The first run of a task is attempt 1.
        assert!(!TaskResultHandler::retry_allowed(
            &policy(0, RetryCondition::AllErrors),
            1,
            &error
        ));
        assert!(!TaskResultHandler::retry_allowed(
            &policy(3, RetryCondition::Never),
            1,
            &error
        ));
        // The default policy, which the fleet used for every task before,
        // retries the same failure.
        assert!(TaskResultHandler::retry_allowed(
            &RetryPolicy::default(),
            1,
            &error
        ));
    }

    #[test]
    fn an_input_context_over_the_size_limit_is_not_retried() {
        // CLOACINA-T-1047: the executor passes this error from the context
        // build to the shared handler as itself. No retry policy allows a
        // retry of it, so the task fails once and no work packet is built.
        use cloacina::retry::RetryCondition;
        let error = ExecutorError::ContextTooLarge {
            kind: "input",
            task: "public::pkg::wf::t".to_string(),
            size_bytes: 20_000_000,
            limit_bytes: 16_777_216,
            largest_keys: "rows (19999000 bytes)".to_string(),
        };
        for condition in [
            RetryCondition::AllErrors,
            RetryCondition::TransientOnly,
            RetryCondition::ErrorPattern {
                patterns: vec!["context too large".to_string()],
            },
        ] {
            assert!(
                !TaskResultHandler::retry_allowed(&policy(3, condition.clone()), 1, &error),
                "retried under {condition:?}"
            );
        }
        // The same text wrapped as a task error, which is what the other
        // context build failures become, would be retried.
        let wrapped = ExecutorError::TaskExecution(TaskError::ExecutionFailed {
            message: format!("dependency context build failed: {error}"),
            task_id: "public::pkg::wf::t".to_string(),
            timestamp: chrono::Utc::now(),
        });
        assert!(TaskResultHandler::retry_allowed(
            &policy(3, RetryCondition::AllErrors),
            1,
            &wrapped
        ));
    }

    #[test]
    fn value_to_context_round_trips_an_object() {
        let v = serde_json::json!({"a": 1, "b": "two"});
        let ctx = value_to_context(v.clone()).unwrap();
        assert_eq!(ctx.get("a"), Some(&serde_json::json!(1)));
        assert_eq!(ctx.get("b"), Some(&serde_json::json!("two")));
    }

    #[test]
    fn value_to_context_accepts_null_as_empty() {
        let ctx = value_to_context(serde_json::Value::Null).unwrap();
        assert!(ctx.data().is_empty());
    }

    #[test]
    fn value_to_context_rejects_array() {
        let v = serde_json::json!([1, 2, 3]);
        assert!(value_to_context(v).is_err());
    }

    #[test]
    fn context_to_json_round_trips_through_value_to_context() {
        let v = serde_json::json!({"a": 1, "b": "two"});
        let ctx = value_to_context(v.clone()).unwrap();
        assert_eq!(context_to_json(&ctx), v);
    }

    // ── D-5 one-time key pool: registry consume → wrap → agent unwrap ────────

    /// End to end at the SERVER boundary. The server takes a one-time pooled key
    /// from the agent's local pool on the replica, and HPKE-wraps a secret to it.
    /// The agent unwraps the secret into `Context::secret` with the matching pooled
    /// private key. Only ciphertext and key_id cross the wire. Each pool key is for
    /// one use: a second dispatch uses a different key. When the pool is empty,
    /// the dispatch fails cleanly.
    #[tokio::test]
    async fn fleet_pool_wrap_unwrap_end_to_end_and_exhaustion() {
        use cloacina::security::{AgentKeyPool, InMemorySecretResolver, resolve_and_wrap_secrets};
        use std::collections::BTreeMap;

        // Agent mints a 1-key pool; the server holds the public entries. The
        // server's pool is the shared table (CLOACINA-T-1172, tested in
        // `fleet_agent_keys` and `tests::fleet_key_pool`); here the in-memory
        // `ServerKeyPool` stands in for it, to test the wrap and the unwrap.
        let mut agent_pool = AgentKeyPool::new();
        let mut server_pool = cloacina::security::ServerKeyPool::from_entries(agent_pool.mint(1));

        // The "gated resolver" the factory would return — here an in-memory one
        // holding the resolved plaintext (stands in for SecretStoreResolver).
        let mut fields = BTreeMap::new();
        fields.insert("password".to_string(), "hunter2".to_string());
        let resolver = InMemorySecretResolver::new(std::collections::HashMap::from([(
            "db".to_string(),
            fields,
        )]));

        // Server side: consume ONE pooled key, wrap to it.
        let key = server_pool.consume().expect("a pooled key to consume");
        let pubkey = cloacina::security::decode_pool_public_key(&key).unwrap();
        let wrapped = resolve_and_wrap_secrets(&resolver, &["db".to_string()], "exec-7", &pubkey)
            .await
            .unwrap();
        assert!(!wrapped[0].ciphertext_b64.contains("hunter2"));

        // Agent side: take the matching one-time private key, unwrap, serve.
        let priv_key = agent_pool.take(&key.key_id).expect("agent holds the key");
        let agent_resolver =
            InMemorySecretResolver::from_wrapped(&priv_key, &wrapped, "exec-7").unwrap();
        let ctx =
            Context::<serde_json::Value>::new().with_secret_resolver(agent_resolver.into_arc());
        assert_eq!(
            ctx.secret("db").await.unwrap().get("password").unwrap(),
            "hunter2"
        );

        // One-time: the pool is now exhausted — a second dispatch gets no key
        // (the executor makes the task wait, never reuse/plaintext).
        assert!(server_pool.consume().is_none());
    }

    // ── CLOACINA-T-1043: what an agent's refusal does to the task row ────────
    //
    // A whole executor on SQLite in memory. The test plays the agent: it reads
    // the work packet from the outbox and sends the report to the coordinator,
    // as the result route does.

    #[cfg(feature = "sqlite")]
    mod refusals {
        use super::*;
        use cloacina::dal::DAL;
        use cloacina::dal::unified::fleet_agents::FleetAgentRegistration;
        use cloacina::database::Database;
        use cloacina::database::universal_types::UniversalTimestamp;
        use cloacina::models::task_execution::{NewTaskExecution, TaskExecution};
        use cloacina::models::workflow_execution::NewWorkflowExecution;
        use cloacina::retry::RetryCondition;
        use cloacina_fleet_protocol::RefusalReason;

        const AGENT: &str = "agent-1";
        const TASK: &str = "public::full_pkg::full_wf::long_task";
        /// How long the task has waited when the test dispatches it.
        const WAITED_SECONDS: i64 = 90;

        struct LongTask {
            retry_policy: RetryPolicy,
        }

        #[async_trait]
        impl cloacina::Task for LongTask {
            async fn execute(
                &self,
                context: Context<serde_json::Value>,
            ) -> Result<Context<serde_json::Value>, TaskError> {
                Ok(context)
            }
            fn id(&self) -> &str {
                "long_task"
            }
            fn dependencies(&self) -> &[TaskNamespace] {
                &[]
            }
            fn retry_policy(&self) -> RetryPolicy {
                self.retry_policy.clone()
            }
        }

        struct Stack {
            dal: DAL,
            coordinator: Arc<FleetCoordinator>,
            executor: Arc<FleetExecutor>,
            /// CLOACINA-T-1084: what another replica on the same database
            /// needs ([`another_replica`]).
            db: Database,
            runtime: Arc<cloacina::Runtime>,
        }

        /// CLOACINA-T-1084: a second server replica on the database of `stack`. It has
        /// its own coordinator and executor, with its own runner id. It has the same
        /// roster and the same loaded task.
        fn another_replica(stack: &Stack) -> Stack {
            another_replica_with(stack, FleetTaskTimeLimits::default())
        }

        /// [`another_replica`] with the server's fleet task time limits.
        fn another_replica_with(stack: &Stack, time_limits: FleetTaskTimeLimits) -> Stack {
            another_replica_with_hold(stack, time_limits, TAKEOVER_STALE_AFTER)
        }

        /// [`another_replica_with`] whose takeover holds `takeover_hold`
        /// after a database outage (CLOACINA-T-1349).
        fn another_replica_with_hold(
            stack: &Stack,
            time_limits: FleetTaskTimeLimits,
            takeover_hold: Duration,
        ) -> Stack {
            let coordinator = Arc::new(FleetCoordinator::new());
            let executor = Arc::new(
                FleetExecutor::new(
                    stack.dal.clone(),
                    stack.dal.clone(),
                    Arc::new(AgentRegistry::new(
                        stack.db.clone(),
                        Duration::from_secs(60),
                    )),
                    coordinator.clone(),
                    cloacina::delivery::WakeHandle::default(),
                    TaskResultHandler::new(
                        stack.dal.clone(),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        None,
                    ),
                    stack.runtime.clone(),
                )
                .with_task_time_limits(time_limits)
                .with_takeover_hold(takeover_hold),
            );
            Stack {
                dal: stack.dal.clone(),
                coordinator,
                executor,
                db: stack.db.clone(),
                runtime: stack.runtime.clone(),
            }
        }

        /// A server with one live agent of capacity 1 in tenant `public`, and
        /// a built package that holds [`TASK`]. The package has no cdylib, so
        /// it runs on an agent of any architecture.
        async fn stack(retry_policy: RetryPolicy) -> Stack {
            stack_with_fetch_wait(
                retry_policy,
                Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
            )
            .await
        }

        /// [`stack`] with the server's `--fleet-artifact-fetch-wait-s`.
        async fn stack_with_fetch_wait(retry_policy: RetryPolicy, fetch_wait: Duration) -> Stack {
            stack_with(
                retry_policy,
                fetch_wait,
                FleetTaskTimeLimits::default(),
                host_target_triple(),
            )
            .await
        }

        /// [`stack_with_fetch_wait`] with the server's fleet task time limits
        /// and the agent of `agent_triple`.
        async fn stack_with(
            retry_policy: RetryPolicy,
            fetch_wait: Duration,
            time_limits: FleetTaskTimeLimits,
            agent_triple: String,
        ) -> Stack {
            use cloacina::database::schema::unified::workflow_packages;
            use diesel::prelude::*;

            let url = format!(
                "file:fleet_executor_test_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            );
            let db = Database::new(&url, "", 5);
            db.run_migrations()
                .await
                .expect("migrations should succeed");
            let dal = DAL::new(db.clone());

            let metadata = serde_json::from_value(serde_json::json!({
                "package_name": "full_pkg",
                "workflow_name": "full_wf",
                "version": "1.0.0",
                "description": null,
                "author": null,
                "tasks": [],
                "graph_data": null,
                "architecture": "any",
                "symbols": [],
            }))
            .unwrap();
            let package_id = dal
                .workflow_packages()
                .store_package_metadata(
                    &uuid::Uuid::new_v4().to_string(),
                    &metadata,
                    cloacina::models::workflow_packages::StorageType::Database,
                    None,
                )
                .await
                .unwrap();
            let built: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(workflow_packages::table.find(UniversalUuid(package_id)))
                        .set((
                            workflow_packages::build_status.eq("success"),
                            workflow_packages::content_hash.eq("digest-1"),
                        ))
                        .execute(conn)
                });
            assert_eq!(built.unwrap(), 1);

            let registry = Arc::new(AgentRegistry::new(db.clone(), Duration::from_secs(60)));
            registry
                .register(
                    FleetAgentRegistration {
                        agent_id: AGENT.to_string(),
                        target_triple: agent_triple,
                        capabilities: vec![],
                        max_concurrency: 1,
                        cpu_millis: None,
                        memory_bytes: None,
                        agent_version: None,
                        protocol_version: None,
                        plugin_interface_version: None,
                    },
                    Vec::new(),
                    // CLOACINA-T-1050: the agent's tenant is its key's.
                    &cloacina::security::ownership::Principal {
                        key_id: uuid::Uuid::new_v4(),
                        tenant_id: Some("public".to_string()),
                        is_admin: false,
                    },
                )
                .await
                .unwrap()
                .expect("a new agent id is free");

            let runtime = Arc::new(cloacina::Runtime::empty());
            runtime.register_task(cloacina::parse_namespace(TASK).unwrap(), move || {
                Arc::new(LongTask {
                    retry_policy: retry_policy.clone(),
                })
            });

            let coordinator = Arc::new(FleetCoordinator::new());
            let executor = Arc::new(
                FleetExecutor::new(
                    dal.clone(),
                    dal.clone(),
                    registry,
                    coordinator.clone(),
                    cloacina::delivery::WakeHandle::default(),
                    TaskResultHandler::new(
                        dal.clone(),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        None,
                    ),
                    runtime.clone(),
                )
                .with_artifact_fetch_wait(fetch_wait)
                .with_task_time_limits(time_limits),
            );
            Stack {
                dal,
                coordinator,
                executor,
                db,
                runtime,
            }
        }

        /// A `Ready` task on attempt 1 that has waited [`WAITED_SECONDS`].
        async fn waiting_task(dal: &DAL) -> TaskReadyEvent {
            use cloacina::database::schema::unified::task_executions;
            use diesel::prelude::*;

            let workflow_id = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "full_wf".into(),
                    workflow_version: "1.0.0".into(),
                    status: "Pending".into(),
                    context_id: None,
                })
                .await
                .unwrap()
                .id;
            let task_id = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: workflow_id,
                    task_name: TASK.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 3,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap()
                .id;
            let since =
                UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(WAITED_SECONDS));
            let aged: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(task_executions::table.find(task_id))
                        .set(task_executions::waiting_since.eq(Some(since)))
                        .execute(conn)
                });
            assert_eq!(aged.unwrap(), 1);
            TaskReadyEvent::new(task_id, workflow_id, TASK.to_string(), 1)
        }

        async fn row(dal: &DAL, event: &TaskReadyEvent) -> TaskExecution {
            dal.task_execution()
                .get_by_id(event.task_execution_id)
                .await
                .unwrap()
        }

        /// The agent side of one dispatch. It waits for the work packet of this task
        /// in the outbox (a row newer than `after`). It waits until the server
        /// stamps the start. Then it reports `outcome` for the `dispatch_id` of the
        /// packet. Returns the id of the outbox row.
        async fn agent_reports(
            stack: &Stack,
            event: &TaskReadyEvent,
            after: i64,
            outcome: AgentOutcome,
        ) -> i64 {
            agent_reports_with_output(stack, event, after, outcome, None).await
        }

        /// [`agent_reports`] with the output of the attempt (CLOACINA-T-1091).
        async fn agent_reports_with_output(
            stack: &Stack,
            event: &TaskReadyEvent,
            after: i64,
            outcome: AgentOutcome,
            output: Option<cloacina_fleet_protocol::AttemptOutput>,
        ) -> i64 {
            agent_reports_on_attempt(stack, event, after, outcome, output, 1)
                .await
                .0
        }

        /// [`agent_reports_with_output`] for a packet of `attempt`. Returns
        /// the id of the outbox row and the packet (CLOACINA-T-1174).
        async fn agent_reports_on_attempt(
            stack: &Stack,
            event: &TaskReadyEvent,
            after: i64,
            outcome: AgentOutcome,
            output: Option<cloacina_fleet_protocol::AttemptOutput>,
            attempt: i32,
        ) -> (i64, WorkPacket) {
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut found = None;
            for _ in 0..400 {
                // SQLite with a shared cache answers "table is locked" when
                // this read meets the executor's enqueue: read again.
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap_or_default();
                if let Some(push) = open.into_iter().find(|push| push.id > after) {
                    found = Some(push);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let push = found.expect("the executor enqueues a work packet for the agent");
            let packet: WorkPacket = serde_json::from_slice(&push.payload).unwrap();
            assert_eq!(
                packet.task_execution_id,
                event.task_execution_id.0.to_string()
            );
            assert_eq!(
                packet.attempt, attempt,
                "the dispatch is of attempt {attempt}"
            );
            // CLOACINA-T-1091: the packet tells the agent how much output to
            // keep.
            assert_eq!(
                packet.output_max_bytes,
                Some(crate::task_output::max_bytes())
            );

            // The start is stamped at dispatch (the timeline reads it).
            let mut started = false;
            for _ in 0..400 {
                if row(&stack.dal, event).await.started_at.is_some() {
                    started = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(started, "the task has a start time while the agent has it");

            let report = AgentResultRequest {
                protocol_version: AGENT_PROTOCOL_VERSION,
                agent_id: AGENT.to_string(),
                task_execution_id: packet.task_execution_id.clone(),
                attempt: packet.attempt,
                dispatch_id: packet.dispatch_id.clone(),
                duration_ms: 0,
                outcome,
                output,
            };
            // CLOACINA-T-1050: a report carries the tenant of its agent.
            let report = crate::fleet_coordinator::CheckedReport {
                agent_tenant: Some("public".to_string()),
                report,
            };
            assert_eq!(
                stack
                    .coordinator
                    .accept(&stack.dal, event.task_execution_id, report)
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Local),
                "the executor waits for this report"
            );
            (push.id, packet)
        }

        fn refused(reason: RefusalReason) -> AgentOutcome {
            AgentOutcome::Refused {
                reason,
                message: "agent at max_concurrency".to_string(),
            }
        }

        /// One dispatch try that the agent answers with `outcome`. Returns the
        /// outbox row id of the packet.
        async fn dispatch(
            stack: &Stack,
            event: &TaskReadyEvent,
            after: i64,
            outcome: AgentOutcome,
        ) -> i64 {
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let push_id = agent_reports(stack, event, after, outcome).await;
            run.await.unwrap().expect("the dispatch returns a result");
            push_id
        }

        /// CLOACINA-T-1091: the server stores the output that an agent sends with a
        /// failure for that attempt. The failure is the task's failure, as before.
        #[tokio::test]
        async fn the_output_of_a_reported_attempt_is_stored_with_its_attempt() {
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = waiting_task(&stack.dal).await;
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            agent_reports_with_output(
                &stack,
                &event,
                0,
                AgentOutcome::Failure {
                    message: "boom".into(),
                    classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                    retry_hint: None,
                },
                Some(cloacina_fleet_protocol::AttemptOutput {
                    text: "loading rows\nTraceback: boom\n".into(),
                    total_bytes: 30,
                    cut: false,
                }),
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");

            assert_eq!(row(&stack.dal, &event).await.status, "Failed");
            let outputs = stack
                .dal
                .task_execution()
                .attempt_outputs(event.task_execution_id, None)
                .await
                .unwrap();
            assert_eq!(outputs.len(), 1);
            assert_eq!(outputs[0].attempt, 1);
            assert_eq!(outputs[0].output, "loading rows\nTraceback: boom\n");
            assert_eq!(outputs[0].total_bytes, 30);
            assert!(!bool::from(outputs[0].cut));
        }

        /// CLOACINA-T-1091: a report with no output stores no row.
        #[tokio::test]
        async fn a_report_with_no_output_stores_no_row() {
            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;
            dispatch(
                &stack,
                &event,
                0,
                AgentOutcome::Success {
                    context: serde_json::json!({}),
                },
            )
            .await;
            assert!(
                stack
                    .dal
                    .task_execution()
                    .attempt_outputs(event.task_execution_id, None)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }

        /// CLOACINA-T-1474: the agent reports two tasks 100 ms and 300 ms
        /// after their dispatch. The mean is 200 ms, plus the time of the
        /// hand-off and the state writes. 0 before the first task finishes.
        /// Then a third task fails: the counters show two completed and one
        /// failed.
        #[tokio::test]
        async fn metrics_report_the_finished_tasks() {
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let metrics = stack.executor.metrics();
            assert_eq!(metrics.avg_duration_ms, 0);
            assert_eq!(metrics.total_executed, 0);
            assert_eq!(metrics.total_failed, 0);

            let mut after = 0;
            for delay_ms in [100, 300] {
                let event = waiting_task(&stack.dal).await;
                let executor = stack.executor.clone();
                let dispatched = event.clone();
                let run = tokio::spawn(async move { executor.execute(dispatched).await });
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                after = agent_reports(
                    &stack,
                    &event,
                    after,
                    AgentOutcome::Success {
                        context: serde_json::json!({}),
                    },
                )
                .await;
                run.await.unwrap().expect("the dispatch returns a result");
                assert_eq!(row(&stack.dal, &event).await.status, "Completed");
            }

            let avg = stack.executor.metrics().avg_duration_ms;
            assert!((200..500).contains(&avg), "avg_duration_ms = {avg}");

            let event = waiting_task(&stack.dal).await;
            dispatch(
                &stack,
                &event,
                after,
                AgentOutcome::Failure {
                    message: "boom".into(),
                    classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                    retry_hint: None,
                },
            )
            .await;
            assert_eq!(row(&stack.dal, &event).await.status, "Failed");
            let metrics = stack.executor.metrics();
            assert_eq!(metrics.total_executed, 2);
            assert_eq!(metrics.total_failed, 1);
        }

        /// CLOACINA-T-1251: the agent finished the task, but the server could
        /// not take its report (the database was away) until after the result
        /// wait. The agent still holds the packet: its heartbeat renews the
        /// lease. The server waits on, takes the report of its own dispatch,
        /// and the task completes on its one attempt.
        #[tokio::test]
        async fn a_report_late_past_the_result_wait_of_a_packet_the_agent_holds_completes_the_task()
        {
            let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
            let stack = stack_with(
                RetryPolicy::builder().max_attempts(1).build(),
                Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
                limits,
                host_target_triple(),
            )
            .await;
            let event = waiting_task(&stack.dal).await;
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });

            // The agent takes the packet.
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut found = None;
            for _ in 0..400 {
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap_or_default();
                if let Some(push) = open.into_iter().next() {
                    found = Some(push);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let push = found.expect("the executor enqueues a work packet for the agent");
            let packet: WorkPacket = serde_json::from_slice(&push.payload).unwrap();
            stack
                .dal
                .delivery_outbox()
                .mark_delivered(push.id)
                .await
                .unwrap();

            // The report cannot reach the server until after the result wait
            // (the limit plus the grace); the agent's heartbeat keeps the
            // lease of the packet meanwhile.
            let late = limits.limit_for(None).result_wait() + Duration::from_secs(4);
            let until = Instant::now() + late;
            while Instant::now() < until {
                stack
                    .dal
                    .delivery_outbox()
                    .renew_delivered(&recipient, &[push.id])
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            assert!(!run.is_finished(), "the server still waits for the report");
            // The cancel went at the limit plus the grace; it does not stop
            // the delivery of a finished result.
            assert_eq!(
                cancels_sent(&stack).await.len(),
                1,
                "the cancel went at the end of the result wait"
            );

            let report = crate::fleet_coordinator::CheckedReport {
                agent_tenant: Some("public".to_string()),
                report: AgentResultRequest {
                    protocol_version: AGENT_PROTOCOL_VERSION,
                    agent_id: AGENT.to_string(),
                    task_execution_id: packet.task_execution_id.clone(),
                    attempt: packet.attempt,
                    dispatch_id: packet.dispatch_id.clone(),
                    duration_ms: 500,
                    outcome: AgentOutcome::Success {
                        context: serde_json::json!({}),
                    },
                    output: None,
                },
            };
            assert_eq!(
                stack
                    .coordinator
                    .accept(&stack.dal, event.task_execution_id, report)
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Local),
                "the late report of the dispatch is taken"
            );
            run.await.unwrap().expect("the dispatch returns a result");
            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1, "the task ran one time");
        }

        /// CLOACINA-T-1251: the agent no longer holds the packet: the packet has
        /// its ack, or its lease has no renewal. The wait ends at the time limit
        /// plus the
        /// grace, as before.
        #[tokio::test]
        async fn the_result_wait_ends_at_its_time_when_the_agent_no_longer_holds_the_packet() {
            let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
            let stack = stack_with(
                RetryPolicy::builder().max_attempts(1).build(),
                Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
                limits,
                host_target_triple(),
            )
            .await;
            let event = waiting_task(&stack.dal).await;
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let started = Instant::now();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut found = None;
            for _ in 0..400 {
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap_or_default();
                if let Some(push) = open.into_iter().next() {
                    found = Some(push);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let push = found.expect("the executor enqueues a work packet for the agent");
            stack
                .dal
                .delivery_outbox()
                .mark_delivered(push.id)
                .await
                .unwrap();
            stack
                .dal
                .delivery_outbox()
                .mark_acked(push.id)
                .await
                .unwrap();

            run.await.unwrap().expect("the dispatch returns a result");
            let waited = started.elapsed();
            let wait = limits.limit_for(None).result_wait();
            assert!(waited >= wait, "waited {waited:?}");
            assert!(
                waited < wait + Duration::from_secs(15),
                "an acked packet is not waited for: {waited:?}"
            );
            assert_eq!(row(&stack.dal, &event).await.status, "Failed");
        }

        /// The cancel rows the server has sent to the agent of the tests.
        async fn cancels_sent(stack: &Stack) -> Vec<i64> {
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 50)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|push| push.kind == CANCEL_PACKET_KIND)
                .map(|push| push.id)
                .collect()
        }

        /// CLOACINA-T-1028 with CLOACINA-T-1251: a task that still runs on a live
        /// agent at its time limit also holds its packet. The heartbeat renews the
        /// lease. The server still gives up at the limit plus the grace and sends the
        /// cancel. It does not wait until the agent lets the packet go. The agent
        /// stops the task and acks the packet. The task fails with the timeout.
        #[tokio::test]
        async fn a_task_still_running_at_its_time_limit_gets_its_cancel_at_the_limit() {
            let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
            let stack = stack_with(
                RetryPolicy::builder().max_attempts(1).build(),
                Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
                limits,
                host_target_triple(),
            )
            .await;
            let event = waiting_task(&stack.dal).await;
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let started = Instant::now();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut found = None;
            for _ in 0..400 {
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap_or_default();
                if let Some(push) = open.into_iter().next() {
                    found = Some(push);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let push = found.expect("the executor enqueues a work packet for the agent");
            stack
                .dal
                .delivery_outbox()
                .mark_delivered(push.id)
                .await
                .unwrap();

            // The task runs on: the agent's heartbeat renews the lease, until
            // the cancel comes.
            let wait = limits.limit_for(None).result_wait();
            let deadline = Instant::now() + wait + Duration::from_secs(10);
            let mut cancelled_after = None;
            while Instant::now() < deadline {
                stack
                    .dal
                    .delivery_outbox()
                    .renew_delivered(&recipient, &[push.id])
                    .await
                    .unwrap();
                if !cancels_sent(&stack).await.is_empty() {
                    cancelled_after = Some(started.elapsed());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let cancelled_after =
                cancelled_after.expect("the server sends the cancel at the limit plus the grace");
            assert!(
                cancelled_after >= wait,
                "the cancel came before the limit: {cancelled_after:?}"
            );
            assert!(!run.is_finished(), "a late report can still come");

            // The agent stops the task, reports nothing and acks the packet.
            stack
                .dal
                .delivery_outbox()
                .mark_acked(push.id)
                .await
                .unwrap();
            run.await.unwrap().expect("the dispatch returns a result");
            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Failed");
            assert_eq!(cancels_sent(&stack).await.len(), 1, "one cancel");
        }

        #[tokio::test]
        async fn a_task_refused_by_a_full_agent_is_ready_again_with_its_attempt_and_its_wait() {
            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;
            let before = row(&stack.dal, &event).await;
            assert!(before.waiting_since.is_some());

            dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready", "the task waits; it did not run");
            assert_eq!(after.attempt, 1, "a refusal for capacity uses no attempt");
            assert_eq!(after.started_at, None, "the task did not start");
            assert_eq!(
                after.waiting_since, before.waiting_since,
                "a refusal does not reset how long the task has waited"
            );
            assert_eq!(after.claimed_by, None, "the claim is released");
            assert!(
                after.retry_at.is_some_and(|at| at.0 > chrono::Utc::now()),
                "the next dispatch try is delayed"
            );
            assert_eq!(after.last_error, None, "a wait is not an error");
        }

        #[tokio::test]
        async fn a_task_refused_by_a_full_agent_is_counted_as_waiting() {
            // `cloacina_waiting_tasks` and
            // `cloacina_oldest_waiting_task_age_seconds` are set from
            // `waiting_task_stats` (CLOACINA-T-1036).
            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;

            dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

            let stats = stack
                .dal
                .task_execution()
                .waiting_task_stats()
                .await
                .unwrap();
            assert_eq!(stats.count, 1);
            assert!(
                stats.oldest_age_seconds(chrono::Utc::now()) >= WAITED_SECONDS as f64,
                "the age counts from before the refused dispatch"
            );
        }

        #[tokio::test]
        async fn a_task_refused_by_a_full_agent_is_dispatched_again_and_completes_on_attempt_1() {
            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;
            let ready_ids = |tasks: Vec<TaskExecution>| -> Vec<UniversalUuid> {
                tasks.into_iter().map(|task| task.id).collect()
            };

            let first = dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

            // Not before the delay, then again in the scheduler's read.
            let ready = stack
                .dal
                .task_execution()
                .get_ready_for_retry()
                .await
                .unwrap();
            assert!(!ready_ids(ready).contains(&event.task_execution_id));
            tokio::time::sleep(NO_CAPACITY_RETRY_DELAY + Duration::from_millis(250)).await;
            let ready = stack
                .dal
                .task_execution()
                .get_ready_for_retry()
                .await
                .unwrap();
            assert!(ready_ids(ready).contains(&event.task_execution_id));

            // The second try: the agent has a free slot and runs the task.
            let done = AgentOutcome::Success {
                context: serde_json::json!({"done": true}),
            };
            let second = dispatch(&stack, &event, first, done).await;
            assert!(second > first, "the second try is a new packet");

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
            assert!(after.started_at.is_some());
            assert_eq!(after.waiting_since, None);
        }

        // CLOACINA-T-1064: a refusal because the agent could not fetch the
        // package artifact is a wait, up to a limit.

        const FETCH_MESSAGE: &str = "GET /v1/agent/artifact/digest-1: connection refused";

        fn fetch_refused() -> AgentOutcome {
            AgentOutcome::Refused {
                reason: RefusalReason::ArtifactFetchFailed,
                message: FETCH_MESSAGE.to_string(),
            }
        }

        /// Make the task's wait for its artifact `seconds` old.
        async fn fetch_wait_started(dal: &DAL, event: &TaskReadyEvent, seconds: i64) {
            use cloacina::database::schema::unified::task_executions;
            use diesel::prelude::*;

            let task_id = event.task_execution_id;
            let since = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(seconds));
            let aged: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(task_executions::table.find(task_id))
                        .set(task_executions::artifact_fetch_wait_since.eq(Some(since)))
                        .execute(conn)
                });
            assert_eq!(aged.unwrap(), 1);
        }

        /// Seconds from now until the task's next dispatch try.
        fn retry_in_seconds(task: &TaskExecution) -> f64 {
            let at = task.retry_at.expect("the next dispatch try has a time");
            (at.0 - chrono::Utc::now()).num_milliseconds() as f64 / 1000.0
        }

        #[tokio::test]
        async fn a_fetch_refusal_leaves_a_task_with_no_retries_ready_on_attempt_1() {
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;
            let before = row(&stack.dal, &event).await;
            assert_eq!(before.artifact_fetch_wait_since, None);

            dispatch(&stack, &event, 0, fetch_refused()).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready", "the task waits; it did not fail");
            assert_eq!(after.attempt, 1, "a fetch refusal uses no attempt");
            assert_eq!(after.started_at, None, "the task did not start");
            assert_eq!(
                after.waiting_since, before.waiting_since,
                "a refusal does not reset how long the task has waited"
            );
            assert_eq!(after.claimed_by, None, "the claim is released");
            let retry_in = retry_in_seconds(&after);
            assert!(
                retry_in > 0.0 && retry_in <= 2.0,
                "the first delay is 2 s, got {retry_in}"
            );
            assert_eq!(after.last_error, None, "a wait is not an error");
            assert!(
                after
                    .artifact_fetch_wait_since
                    .is_some_and(|at| (chrono::Utc::now() - at.0).num_seconds() < 5),
                "the row records from when the task waits for its artifact"
            );
        }

        #[tokio::test]
        async fn a_task_that_waits_for_its_artifact_is_counted_as_waiting() {
            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;

            dispatch(&stack, &event, 0, fetch_refused()).await;

            let stats = stack
                .dal
                .task_execution()
                .waiting_task_stats()
                .await
                .unwrap();
            assert_eq!(stats.count, 1);
            assert!(stats.oldest_age_seconds(chrono::Utc::now()) >= WAITED_SECONDS as f64);
        }

        #[tokio::test]
        async fn a_task_that_waits_for_its_artifact_completes_on_attempt_1_when_the_fetch_works() {
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;

            let first = dispatch(&stack, &event, 0, fetch_refused()).await;
            let second = dispatch(&stack, &event, first, fetch_refused()).await;
            let waiting = row(&stack.dal, &event).await;
            assert_eq!(waiting.status, "Ready");
            assert_eq!(waiting.attempt, 1);

            let done = AgentOutcome::Success {
                context: serde_json::json!({"done": true}),
            };
            let third = dispatch(&stack, &event, second, done).await;
            assert!(third > second, "each try is a new packet");

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
            assert!(after.started_at.is_some());
            assert_eq!(after.waiting_since, None);
        }

        #[tokio::test]
        async fn fetch_refusals_do_not_use_up_retry_attempts() {
            let stack = stack(policy(3, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;

            // More refusals than the policy has attempts.
            let mut last = 0;
            let mut stamped = None;
            for refusal in 1..=5 {
                last = dispatch(&stack, &event, last, fetch_refused()).await;
                let task = row(&stack.dal, &event).await;
                assert_eq!(task.status, "Ready", "refusal {refusal}");
                assert_eq!(task.attempt, 1, "refusal {refusal} used an attempt");
                assert!(task.artifact_fetch_wait_since.is_some());
                if refusal > 1 {
                    assert_eq!(
                        task.artifact_fetch_wait_since, stamped,
                        "the wait counts from the first refusal"
                    );
                }
                stamped = task.artifact_fetch_wait_since;
            }

            // Past the limit, the refusal is one failed attempt: the policy
            // schedules attempt 2, which gets the full wait again.
            fetch_wait_started(
                &stack.dal,
                &event,
                DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64 + 1,
            )
            .await;
            dispatch(&stack, &event, last, fetch_refused()).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready", "the policy retries");
            assert_eq!(after.attempt, 2, "the limit uses one attempt");
            assert_eq!(after.artifact_fetch_wait_since, None);
        }

        #[tokio::test]
        async fn a_task_whose_artifact_stays_out_of_reach_fails_at_the_limit() {
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;

            // Under the limit the task waits, with a delay that grows to 30 s.
            let first = dispatch(&stack, &event, 0, fetch_refused()).await;
            fetch_wait_started(&stack.dal, &event, 100).await;
            let second = dispatch(&stack, &event, first, fetch_refused()).await;
            let waiting = row(&stack.dal, &event).await;
            assert_eq!(waiting.status, "Ready");
            let retry_in = retry_in_seconds(&waiting);
            assert!(
                retry_in > 25.0 && retry_in <= 30.0,
                "the delay is at its 30 s cap, got {retry_in}"
            );

            // Just under the limit, the last try comes at the limit.
            fetch_wait_started(
                &stack.dal,
                &event,
                DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64 - 10,
            )
            .await;
            let third = dispatch(&stack, &event, second, fetch_refused()).await;
            let waiting = row(&stack.dal, &event).await;
            assert_eq!(waiting.status, "Ready");
            let retry_in = retry_in_seconds(&waiting);
            assert!(
                retry_in > 5.0 && retry_in <= 10.0,
                "the delay is what is left of the limit, got {retry_in}"
            );

            // Past the limit the attempt fails, and the task has no retries.
            fetch_wait_started(
                &stack.dal,
                &event,
                DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64 + 1,
            )
            .await;
            dispatch(&stack, &event, third, fetch_refused()).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Failed");
            assert_eq!(after.attempt, 1);
            let error = after.last_error.expect("a failed task has its error");
            assert!(
                error.contains("could not fetch the package artifact")
                    && error.contains("ArtifactFetchFailed")
                    && error.contains(FETCH_MESSAGE)
                    && error.contains("gave up after 30")
                    && error.contains("(limit 300 s)"),
                "the error names the artifact fetch and the limit: {error}"
            );
        }

        #[tokio::test]
        async fn with_a_fetch_wait_of_zero_the_first_fetch_refusal_fails_the_attempt() {
            let stack =
                stack_with_fetch_wait(policy(1, RetryCondition::AllErrors), Duration::ZERO).await;
            let event = waiting_task(&stack.dal).await;

            dispatch(&stack, &event, 0, fetch_refused()).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Failed");
            assert_eq!(after.attempt, 1);
            assert!(
                after
                    .last_error
                    .is_some_and(|e| e.contains("could not fetch the package artifact"))
            );
        }

        #[test]
        fn the_fetch_retry_delay_grows_from_2_s_to_30_s_and_ends_at_the_limit() {
            let limit = Duration::from_secs(300);
            let delay = |waited_s: u64| {
                artifact_fetch_retry_delay(Duration::from_secs(waited_s), limit).as_secs()
            };
            assert_eq!(delay(0), 2);
            assert_eq!(delay(2), 2);
            assert_eq!(delay(6), 6);
            assert_eq!(delay(14), 14);
            assert_eq!(delay(30), 30);
            assert_eq!(delay(200), 30);
            assert_eq!(delay(290), 10, "the last try comes at the limit");
            assert_eq!(delay(299), 2, "never under 2 s");
            // A limit under the first delay still waits 2 s between tries.
            assert_eq!(
                artifact_fetch_retry_delay(Duration::ZERO, Duration::from_secs(1)),
                Duration::from_secs(2)
            );
        }

        // The other refusals are failed attempts under the task's own retry
        // policy (CLOACINA-T-1014). These two tests record that, they do not
        // judge it.

        #[tokio::test]
        async fn a_runtime_load_refusal_uses_a_retry_attempt() {
            let stack = stack(policy(3, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;

            dispatch(&stack, &event, 0, refused(RefusalReason::RuntimeLoadFailed)).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready");
            assert_eq!(after.attempt, 2);
            assert_eq!(after.artifact_fetch_wait_since, None);
        }

        #[tokio::test]
        async fn a_runtime_load_refusal_fails_a_task_with_no_retries() {
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;

            dispatch(&stack, &event, 0, refused(RefusalReason::RuntimeLoadFailed)).await;

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Failed");
            assert_eq!(after.attempt, 1);
            assert!(
                after
                    .last_error
                    .is_some_and(|e| e.contains("agent refused (RuntimeLoadFailed)"))
            );
        }

        // ── CLOACINA-T-1174: the attempt number in the work packet ───────────

        /// The packet of attempt 1 has 1 in the context, and the packet of the retry
        /// has 2. The saved result has no attempt number, also when the agent's
        /// context returns one.
        #[tokio::test]
        async fn the_work_packet_carries_the_attempt_and_the_saved_result_does_not() {
            use cloacina::TASK_ATTEMPT_KEY;

            let stack = stack(policy(3, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;

            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let (first, packet) = agent_reports_on_attempt(
                &stack,
                &event,
                0,
                AgentOutcome::Failure {
                    message: "planned failure of attempt 1".into(),
                    classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                    retry_hint: None,
                },
                None,
                1,
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");
            assert_eq!(packet.context[TASK_ATTEMPT_KEY], serde_json::json!(1));
            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready");
            assert_eq!(after.attempt, 2);

            let retry = TaskReadyEvent::new(
                event.task_execution_id,
                event.workflow_execution_id,
                TASK.to_string(),
                after.attempt,
            );
            let executor = stack.executor.clone();
            let dispatched = retry.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let (_, packet) = agent_reports_on_attempt(
                &stack,
                &retry,
                first,
                AgentOutcome::Success {
                    context: serde_json::json!({"done": true, TASK_ATTEMPT_KEY: 2}),
                },
                None,
                2,
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");
            assert_eq!(packet.context[TASK_ATTEMPT_KEY], serde_json::json!(2));
            assert_eq!(row(&stack.dal, &event).await.status, "Completed");

            let metadata = stack
                .dal
                .task_execution_metadata()
                .get_by_task_execution(event.task_execution_id)
                .await
                .unwrap();
            let saved = stack
                .dal
                .context()
                .read::<serde_json::Value>(metadata.context_id.expect("a saved context"))
                .await
                .unwrap();
            assert_eq!(saved.get("done"), Some(&serde_json::json!(true)));
            assert!(saved.get(TASK_ATTEMPT_KEY).is_none(), "{:?}", saved.data());
        }

        // ── CLOACINA-T-1201: the target of the primary build ────────────────

        /// A target that is not this server's.
        fn compiler_target() -> String {
            if host_target_triple() == "riscv64-linux" {
                "s390x-linux".to_string()
            } else {
                "riscv64-linux".to_string()
            }
        }

        /// The package of the stack becomes a Rust build (a library) whose
        /// metadata document records the compiler's target.
        async fn rust_build_of(dal: &DAL, target: &str) {
            use cloacina::database::schema::unified::workflow_packages;
            use cloacina::database::universal_types::UniversalBinary;
            use diesel::prelude::*;

            let document = serde_json::json!({
                "format_version": cloacina::registry::PACKAGE_DESCRIPTION_VERSION,
                "language": "rust",
                "described_by": "test",
                "package_name": "full_pkg",
                "workflow_name": "full_wf",
                "target_triple": target,
            })
            .to_string();
            let built: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(
                        workflow_packages::table
                            .filter(workflow_packages::package_name.eq("full_pkg")),
                    )
                    .set((
                        workflow_packages::compiled_data
                            .eq(Some(UniversalBinary::new(b"a library".to_vec()))),
                        workflow_packages::metadata_document.eq(Some(document)),
                    ))
                    .execute(conn)
                });
            assert_eq!(built.unwrap(), 1);
        }

        /// CLOACINA-T-1201: the compiler built the primary for a target that is not
        /// the server's. There are two agents: one of the server's target and one of
        /// the compiler's target. The task goes to the agent of the compiler's target,
        /// and the packet names that target.
        #[tokio::test]
        async fn a_primary_build_of_another_target_goes_to_an_agent_of_that_target() {
            let target = compiler_target();
            let stack = stack_with(
                policy(1, RetryCondition::AllErrors),
                Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
                FleetTaskTimeLimits::default(),
                target.clone(),
            )
            .await;
            rust_build_of(&stack.dal, &target).await;
            // An agent of the server's own target, with room.
            AgentRegistry::new(stack.db.clone(), Duration::from_secs(60))
                .register(
                    FleetAgentRegistration {
                        agent_id: "agent-of-the-server-target".to_string(),
                        target_triple: host_target_triple(),
                        capabilities: vec![],
                        max_concurrency: 4,
                        cpu_millis: None,
                        memory_bytes: None,
                        agent_version: None,
                        protocol_version: None,
                        plugin_interface_version: None,
                    },
                    Vec::new(),
                    &cloacina::security::ownership::Principal {
                        key_id: uuid::Uuid::new_v4(),
                        tenant_id: Some("public".to_string()),
                        is_admin: false,
                    },
                )
                .await
                .unwrap()
                .expect("a new agent id is free");
            let event = waiting_task(&stack.dal).await;

            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let (_, packet) = agent_reports_on_attempt(
                &stack,
                &event,
                0,
                AgentOutcome::Success {
                    context: serde_json::json!({}),
                },
                None,
                1,
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");
            assert_eq!(packet.artifact.build_target_triple, target);
            assert_eq!(packet.language.as_deref(), Some("rust"));
            assert_eq!(row(&stack.dal, &event).await.status, "Completed");
        }

        // ── CLOACINA-T-1137: the dependency context of the pinned version ───

        /// The execution's version (1.0.0) has `long_task` depend on
        /// `extract`. Version 2.0.0 is active and loaded, and its `long_task`
        /// depends on nothing. The work packet carries the output of
        /// `extract`, as version 1.0.0 says.
        #[tokio::test]
        async fn the_dependency_context_comes_from_the_pinned_version() {
            use cloacina::database::schema::unified::workflow_packages;
            use cloacina::models::task_execution_metadata::NewTaskExecutionMetadata;
            use diesel::prelude::*;

            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;

            // Version 1.0.0 (the row of `stack`) lists the edge.
            let v1_metadata = serde_json::json!({
                "package_name": "full_pkg",
                "workflow_name": "full_wf",
                "version": "1.0.0",
                "description": null,
                "author": null,
                "tasks": [
                    {"index": 0, "local_id": "extract",
                     "namespaced_id_template": "{tenant}::full_pkg::full_wf::extract",
                     "dependencies": [], "description": "", "source_location": ""},
                    {"index": 1, "local_id": "long_task",
                     "namespaced_id_template": "{tenant}::full_pkg::full_wf::long_task",
                     "dependencies": ["extract"], "description": "", "source_location": ""},
                ],
                "graph_data": null,
                "architecture": "any",
                "symbols": [],
            })
            .to_string();
            let set: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(stack.dal, |conn| {
                    diesel::update(
                        workflow_packages::table
                            .filter(workflow_packages::package_name.eq("full_pkg")),
                    )
                    .set(workflow_packages::metadata.eq(v1_metadata))
                    .execute(conn)
                });
            assert_eq!(set.unwrap(), 1);

            // The execution starts on version 1.0.0: its first task pinned it.
            let v1 = stack
                .dal
                .workflow_packages()
                .resolve_dispatch_for_execution(event.workflow_execution_id, "full_pkg", None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(v1.version, "1.0.0");

            // `extract` completed with an output.
            let extract = "public::full_pkg::full_wf::extract";
            let extract_row = stack
                .dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: event.workflow_execution_id,
                    task_name: extract.into(),
                    status: "Completed".into(),
                    attempt: 1,
                    max_attempts: 3,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap();
            let mut output = Context::new();
            output.insert("rows", serde_json::json!(42)).unwrap();
            let context_id = stack.dal.context().create(&output).await.unwrap();
            stack
                .dal
                .task_execution_metadata()
                .create(NewTaskExecutionMetadata {
                    task_execution_id: extract_row.id,
                    workflow_execution_id: event.workflow_execution_id,
                    task_name: extract.into(),
                    context_id,
                    context_size_bytes: None,
                })
                .await
                .unwrap();

            // Version 2.0.0 becomes active; the loaded `long_task` (of
            // `stack`) has no dependency.
            let v2_metadata = serde_json::from_value(serde_json::json!({
                "package_name": "full_pkg",
                "workflow_name": "full_wf",
                "version": "2.0.0",
                "description": null,
                "author": null,
                "tasks": [],
                "graph_data": null,
                "architecture": "any",
                "symbols": [],
            }))
            .unwrap();
            let v1_id = UniversalUuid(v1.package_id);
            let retired: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(stack.dal, |conn| {
                    diesel::update(workflow_packages::table.find(v1_id))
                        .set(
                            workflow_packages::superseded
                                .eq(cloacina::database::universal_types::UniversalBool(true)),
                        )
                        .execute(conn)
                });
            assert_eq!(retired.unwrap(), 1);
            let v2_id = stack
                .dal
                .workflow_packages()
                .store_package_metadata(
                    &uuid::Uuid::new_v4().to_string(),
                    &v2_metadata,
                    cloacina::models::workflow_packages::StorageType::Database,
                    None,
                )
                .await
                .unwrap();
            let built: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(stack.dal, |conn| {
                    diesel::update(workflow_packages::table.find(UniversalUuid(v2_id)))
                        .set((
                            workflow_packages::build_status.eq("success"),
                            workflow_packages::content_hash.eq("digest-2"),
                        ))
                        .execute(conn)
                });
            assert_eq!(built.unwrap(), 1);

            // Dispatch `long_task` and read its packet.
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut packet = None;
            for _ in 0..400 {
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap_or_default();
                if let Some(push) = open.into_iter().next() {
                    packet = Some(serde_json::from_slice::<WorkPacket>(&push.payload).unwrap());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let packet = packet.expect("the executor enqueues a work packet");
            agent_reports(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;
            run.await.unwrap().expect("the dispatch returns a result");

            assert_eq!(packet.artifact.digest, "digest-1", "the pinned build");
            assert_eq!(
                packet.context.get("rows"),
                Some(&serde_json::json!(42)),
                "the packet carries the output of `extract`, a dependency in the \
                 pinned version: {}",
                packet.context
            );
        }

        // ── CLOACINA-T-1146: retry policy, time limit and placement ─────────

        /// The execution's version (1.0.0) gives `long_task` three attempts, a 600 s
        /// limit, the pool `large` and the inline mark. Version 2.0.0 is active. The
        /// loaded `long_task` has one attempt, no limit of its own and no placement.
        /// The dispatch follows version 1.0.0. The packet goes to the agent of pool
        /// `large` with 600 s and the inline mark. A failure leaves the task `Ready`
        /// for attempt 2.
        #[tokio::test]
        async fn retry_policy_time_limit_and_placement_come_from_the_pinned_version() {
            use cloacina::database::schema::unified::workflow_packages;
            use diesel::prelude::*;

            const LARGE_AGENT: &str = "agent-large";
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            let event = waiting_task(&stack.dal).await;
            AgentRegistry::new(stack.db.clone(), Duration::from_secs(60))
                .register(
                    FleetAgentRegistration {
                        agent_id: LARGE_AGENT.to_string(),
                        target_triple: host_target_triple(),
                        capabilities: vec!["pool:large".to_string()],
                        max_concurrency: 1,
                        cpu_millis: None,
                        memory_bytes: None,
                        agent_version: None,
                        protocol_version: None,
                        plugin_interface_version: None,
                    },
                    Vec::new(),
                    &cloacina::security::ownership::Principal {
                        key_id: uuid::Uuid::new_v4(),
                        tenant_id: Some("public".to_string()),
                        is_admin: false,
                    },
                )
                .await
                .unwrap()
                .expect("a new agent id is free");

            // Version 1.0.0 (the row of `stack`) stores its document.
            let document = serde_json::json!({
                "format_version": 2,
                "language": "python",
                "described_by": "test",
                "package_name": "full_pkg",
                "workflow_name": "full_wf",
                "tasks": [{
                    "index": 0,
                    "id": "long_task",
                    "namespaced_id_template": "{tenant}::full_pkg::full_wf::long_task",
                    "dependencies": [],
                    "trigger_rules": {"type": "Always"},
                    "retry_policy": policy(3, RetryCondition::AllErrors),
                    "timeout_seconds": 600,
                    "pool": "large",
                    "inline": true,
                }],
            })
            .to_string();
            let set: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(stack.dal, |conn| {
                    diesel::update(
                        workflow_packages::table
                            .filter(workflow_packages::package_name.eq("full_pkg")),
                    )
                    .set(workflow_packages::metadata_document.eq(Some(document)))
                    .execute(conn)
                });
            assert_eq!(set.unwrap(), 1);

            // The execution starts on version 1.0.0.
            let v1 = stack
                .dal
                .workflow_packages()
                .resolve_dispatch_for_execution(event.workflow_execution_id, "full_pkg", None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(v1.version, "1.0.0");

            // Version 2.0.0 becomes active, with no document.
            let v1_id = UniversalUuid(v1.package_id);
            let retired: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(stack.dal, |conn| {
                    diesel::update(workflow_packages::table.find(v1_id))
                        .set(
                            workflow_packages::superseded
                                .eq(cloacina::database::universal_types::UniversalBool(true)),
                        )
                        .execute(conn)
                });
            assert_eq!(retired.unwrap(), 1);
            let v2_metadata = serde_json::from_value(serde_json::json!({
                "package_name": "full_pkg",
                "workflow_name": "full_wf",
                "version": "2.0.0",
                "description": null,
                "author": null,
                "tasks": [],
                "graph_data": null,
                "architecture": "any",
                "symbols": [],
            }))
            .unwrap();
            let v2_id = stack
                .dal
                .workflow_packages()
                .store_package_metadata(
                    &uuid::Uuid::new_v4().to_string(),
                    &v2_metadata,
                    cloacina::models::workflow_packages::StorageType::Database,
                    None,
                )
                .await
                .unwrap();
            let built: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(stack.dal, |conn| {
                    diesel::update(workflow_packages::table.find(UniversalUuid(v2_id)))
                        .set((
                            workflow_packages::build_status.eq("success"),
                            workflow_packages::content_hash.eq("digest-2"),
                        ))
                        .execute(conn)
                });
            assert_eq!(built.unwrap(), 1);

            // Dispatch; the packet goes to one of the two agents.
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let mut found = None;
            for _ in 0..400 {
                for agent in [AGENT, LARGE_AGENT] {
                    let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, agent);
                    let open = stack
                        .dal
                        .delivery_outbox()
                        .list_open_for_recipient(&recipient, 10)
                        .await
                        .unwrap_or_default();
                    if let Some(push) = open.into_iter().next() {
                        found = Some((
                            agent,
                            serde_json::from_slice::<WorkPacket>(&push.payload).unwrap(),
                        ));
                    }
                }
                if found.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let (agent, packet) = found.expect("the executor enqueues a work packet");
            for _ in 0..400 {
                if row(&stack.dal, &event).await.started_at.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let report = crate::fleet_coordinator::CheckedReport {
                agent_tenant: Some("public".to_string()),
                report: AgentResultRequest {
                    protocol_version: AGENT_PROTOCOL_VERSION,
                    agent_id: agent.to_string(),
                    task_execution_id: packet.task_execution_id.clone(),
                    attempt: packet.attempt,
                    dispatch_id: packet.dispatch_id.clone(),
                    duration_ms: 0,
                    outcome: AgentOutcome::Failure {
                        message: "boom".into(),
                        classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                        retry_hint: None,
                    },
                    output: None,
                },
            };
            stack
                .coordinator
                .accept(&stack.dal, event.task_execution_id, report)
                .await
                .expect("the executor waits for this report");
            run.await.unwrap().expect("the dispatch returns a result");
            let after = row(&stack.dal, &event).await;

            assert_eq!(packet.artifact.digest, "digest-1", "the pinned build");
            assert_eq!(
                (agent, packet.pool.as_deref(), packet.inline),
                (LARGE_AGENT, Some("large"), true),
                "the placement of the pinned version"
            );
            assert_eq!(
                packet.timeout_seconds, 600,
                "the time limit of the pinned version"
            );
            assert_eq!(
                (after.status.as_str(), after.attempt),
                ("Ready", 2),
                "the retry policy of the pinned version gives three attempts"
            );
        }

        // ── CLOACINA-T-1084: the replica that sent a task stops ─────────────
        //
        // Two replicas are two stacks over one database. Replica A dispatches
        // and stops: its `execute` future is dropped and its claim heartbeat
        // is made two minutes old. Replica B runs the stale claim sweeper and
        // the scheduler, as every replica does, and the agent's report of
        // the first dispatch reaches B.
        mod takeover {
            use super::*;
            use cloacina::execution_planner::stale_claim_sweeper::{
                StaleClaimSweeper, StaleClaimSweeperConfig,
            };

            /// The open work packets of the task, oldest first.
            async fn packets(stack: &Stack, event: &TaskReadyEvent) -> Vec<(i64, WorkPacket)> {
                let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
                let mut found = Vec::new();
                for push in stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 100)
                    .await
                    .unwrap_or_default()
                {
                    let packet: WorkPacket = serde_json::from_slice(&push.payload).unwrap();
                    if packet.task_execution_id == event.task_execution_id.0.to_string() {
                        found.push((push.id, packet));
                    }
                }
                found.sort_by_key(|(id, _)| *id);
                found
            }

            /// Replica A dispatches the task. The agent has the packet, and the start has
            /// its stamp. Then A stops. Returns the row of the packet and the packet.
            async fn dispatched_then_replica_stops(
                a: &Stack,
                event: &TaskReadyEvent,
            ) -> (i64, WorkPacket) {
                let executor = a.executor.clone();
                let dispatched = event.clone();
                let run = tokio::spawn(async move { executor.execute(dispatched).await });
                let mut sent = None;
                for _ in 0..400 {
                    if let Some(first) = packets(a, event).await.into_iter().next()
                        && row(&a.dal, event).await.started_at.is_some()
                    {
                        sent = Some(first);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let sent = sent.expect("replica A sends the packet and stamps the start");
                // Replica A stops: its wait and its claim heartbeat end.
                run.abort();
                let _ = run.await;
                age_claim(&a.dal, event, 120).await;
                sent
            }

            /// Make the claim's heartbeat `seconds` old.
            async fn age_claim(dal: &DAL, event: &TaskReadyEvent, seconds: i64) {
                use cloacina::database::schema::unified::task_executions;
                use diesel::prelude::*;

                let task_id = event.task_execution_id;
                let at =
                    UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(seconds));
                let aged: Result<usize, diesel::result::Error> =
                    cloacina::interact_on_backend!(dal, |conn| {
                        diesel::update(task_executions::table.find(task_id))
                            .set(task_executions::heartbeat_at.eq(Some(at)))
                            .execute(conn)
                    });
                assert_eq!(aged.unwrap(), 1);
            }

            /// One pass of the stale claim sweeper of a runner whose default
            /// executor is the fleet, past its start grace.
            async fn sweep(dal: &DAL) {
                let (_tx, rx) = tokio::sync::watch::channel(false);
                let sweeper = StaleClaimSweeper::new(
                    Arc::new(dal.clone()),
                    StaleClaimSweeperConfig {
                        stale_threshold: Duration::from_millis(50),
                        leave_fleet_dispatches: true,
                        ..StaleClaimSweeperConfig::default()
                    },
                    rx,
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
                sweeper.sweep().await;
            }

            /// One scheduler tick of `replica`: it dispatches the task if the
            /// task is in its read of ready tasks.
            async fn scheduler_tick(replica: &Stack, event: &TaskReadyEvent) {
                let ready = replica
                    .dal
                    .task_execution()
                    .get_ready_for_retry()
                    .await
                    .unwrap();
                if ready.iter().any(|task| task.id == event.task_execution_id) {
                    let executor = replica.executor.clone();
                    let dispatched = event.clone();
                    tokio::spawn(async move { executor.execute(dispatched).await });
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }

            /// The agent's report of `packet`, as the result route hands it in.
            fn report(
                packet: &WorkPacket,
                outcome: AgentOutcome,
            ) -> crate::fleet_coordinator::CheckedReport {
                crate::fleet_coordinator::CheckedReport {
                    agent_tenant: Some("public".to_string()),
                    report: AgentResultRequest {
                        protocol_version: AGENT_PROTOCOL_VERSION,
                        agent_id: AGENT.to_string(),
                        task_execution_id: packet.task_execution_id.clone(),
                        attempt: packet.attempt,
                        dispatch_id: packet.dispatch_id.clone(),
                        duration_ms: 0,
                        outcome,
                        output: None,
                    },
                }
            }

            fn done() -> AgentOutcome {
                AgentOutcome::Success {
                    context: serde_json::json!({"done": true}),
                }
            }

            /// Waits until the task row has `status` and has no claim.
            async fn until_status(
                dal: &DAL,
                event: &TaskReadyEvent,
                status: &str,
            ) -> TaskExecution {
                for _ in 0..500 {
                    let task = row(dal, event).await;
                    if task.status == status && task.claimed_by.is_none() {
                        return task;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                row(dal, event).await
            }

            #[tokio::test]
            async fn a_task_whose_replica_stopped_is_sent_once_and_finishes_once() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let event = waiting_task(&a.dal).await;

                let (_, first) = dispatched_then_replica_stops(&a, &event).await;

                // What every replica runs.
                sweep(&b.dal).await;
                assert_eq!(
                    b.executor.take_over_stale_dispatches().await,
                    vec![(event.task_execution_id, Takeover::Waiting)]
                );
                scheduler_tick(&b, &event).await;

                let sent = packets(&b, &event).await;
                assert_eq!(
                    sent.len(),
                    1,
                    "the task was sent again while its agent still runs it: dispatch ids {:?}",
                    sent.iter()
                        .map(|(_, p)| p.dispatch_id.clone())
                        .collect::<Vec<_>>()
                );

                // The agent finishes the first dispatch and reports to B.
                b.coordinator
                    .accept(&b.dal, event.task_execution_id, report(&first, done()))
                    .await
                    .unwrap();
                b.coordinator.collect_stored(&b.dal).await.unwrap();

                let after = until_status(&b.dal, &event, "Completed").await;
                assert_eq!(
                    after.status, "Completed",
                    "the report of the first dispatch resolves the task"
                );
                assert_eq!(after.attempt, 1);
                assert_eq!(after.recovery_attempts, 0, "not recovered: taken over");
                assert_eq!(after.claimed_by, None);
                assert_eq!(after.fleet_dispatch_id, None);
                assert_eq!(packets(&b, &event).await.len(), 1);
            }

            #[tokio::test]
            async fn the_sweeper_of_a_fleet_runner_leaves_the_dispatch_in_flight() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let event = waiting_task(&a.dal).await;
                let (row_id, first) = dispatched_then_replica_stops(&a, &event).await;

                let before = row(&a.dal, &event).await;
                assert_eq!(before.fleet_dispatch_id, first.dispatch_id);
                assert_eq!(before.fleet_packet_row_id, Some(row_id));

                sweep(&a.dal).await;
                let after = row(&a.dal, &event).await;
                assert_eq!(after.status, "Running");
                assert_eq!(after.claimed_by, before.claimed_by);
                assert_eq!(after.recovery_attempts, 0);
            }

            /// A runner whose default executor is not the fleet has no
            /// takeover: its sweeper recovers the row as before.
            #[tokio::test]
            async fn the_sweeper_of_another_runner_still_recovers_a_stale_fleet_dispatch() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let event = waiting_task(&a.dal).await;
                dispatched_then_replica_stops(&a, &event).await;

                let (_tx, rx) = tokio::sync::watch::channel(false);
                let sweeper = StaleClaimSweeper::new(
                    Arc::new(a.dal.clone()),
                    StaleClaimSweeperConfig {
                        stale_threshold: Duration::from_millis(50),
                        ..StaleClaimSweeperConfig::default()
                    },
                    rx,
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
                sweeper.sweep().await;

                let after = row(&a.dal, &event).await;
                assert_eq!(after.status, "Ready");
                assert_eq!(after.recovery_attempts, 1);
                assert_eq!(after.fleet_dispatch_id, None);
            }

            /// The agent finished while no replica waited: its report reached
            /// a third replica, which stored it, and the agent acked the
            /// packet. The replica that takes over takes the report.
            #[tokio::test]
            async fn a_report_stored_while_nobody_waited_resolves_the_task_on_takeover() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let c = another_replica(&a);
                let event = waiting_task(&a.dal).await;
                let (row_id, first) = dispatched_then_replica_stops(&a, &event).await;

                assert_eq!(
                    c.coordinator
                        .accept(&c.dal, event.task_execution_id, report(&first, done()))
                        .await,
                    Ok(crate::fleet_coordinator::Accepted::Stored)
                );
                assert!(
                    a.dal
                        .delivery_outbox()
                        .mark_acked_for(
                            row_id,
                            &format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT),
                            Some("public")
                        )
                        .await
                        .unwrap()
                );

                sweep(&b.dal).await;
                assert_eq!(
                    b.executor.take_over_stale_dispatches().await,
                    vec![(event.task_execution_id, Takeover::StoredReport)]
                );
                scheduler_tick(&b, &event).await;

                let after = until_status(&b.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
                assert_eq!(after.attempt, 1);
                assert_eq!(after.recovery_attempts, 0);
                assert!(packets(&b, &event).await.is_empty(), "no second packet");
            }

            /// The agent died during the restart and the dead-agent reclaim
            /// moved its packet to another agent. The wait taken over takes
            /// the report of that agent.
            #[tokio::test]
            async fn a_packet_moved_to_another_agent_is_reported_by_it_and_finishes_once() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let event = waiting_task(&a.dal).await;
                let (_, first) = dispatched_then_replica_stops(&a, &event).await;
                let moved = a
                    .dal
                    .delivery_outbox()
                    .reassign_open_rows(
                        &format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT),
                        &format!("{}agent-2", AGENT_RECIPIENT_PREFIX),
                    )
                    .await
                    .unwrap();
                assert_eq!(moved, 1);

                sweep(&b.dal).await;
                assert_eq!(
                    b.executor.take_over_stale_dispatches().await,
                    vec![(event.task_execution_id, Takeover::Waiting)]
                );
                scheduler_tick(&b, &event).await;

                let mut from_agent_2 = report(&first, done());
                from_agent_2.report.agent_id = "agent-2".to_string();
                assert_eq!(
                    b.coordinator
                        .accept(&b.dal, event.task_execution_id, from_agent_2)
                        .await,
                    Ok(crate::fleet_coordinator::Accepted::Local)
                );
                let after = until_status(&b.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
                assert_eq!(after.attempt, 1);
            }

            /// No report comes: the packet has its ack and the database holds
            /// nothing. The row goes back to the sweeper, and the sweeper sends the
            /// task again, once.
            #[tokio::test]
            async fn a_lost_dispatch_is_sent_again_once() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let event = waiting_task(&a.dal).await;
                let (row_id, _) = dispatched_then_replica_stops(&a, &event).await;
                assert!(
                    a.dal
                        .delivery_outbox()
                        .mark_acked_for(
                            row_id,
                            &format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT),
                            Some("public")
                        )
                        .await
                        .unwrap()
                );

                assert_eq!(
                    b.executor.take_over_stale_dispatches().await,
                    vec![(event.task_execution_id, Takeover::Lost)]
                );
                sweep(&b.dal).await;
                let swept = row(&b.dal, &event).await;
                assert_eq!(swept.status, "Ready");
                assert_eq!(swept.recovery_attempts, 1);

                scheduler_tick(&b, &event).await;
                let sent = packets(&b, &event).await;
                assert_eq!(sent.len(), 1, "one new dispatch");
                assert_ne!(sent[0].0, row_id);
                // A second pass finds nothing to take over: the new dispatch
                // is live.
                assert!(b.executor.take_over_stale_dispatches().await.is_empty());

                let (_, second) = &sent[0];
                b.coordinator
                    .accept(&b.dal, event.task_execution_id, report(second, done()))
                    .await
                    .unwrap();
                let after = until_status(&b.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
            }

            /// A runner of the previous release takes the claim of the row
            /// and sends the task as its own dispatch, then stops too. Its
            /// code does not know the dispatch columns: it leaves them as
            /// they are, and its heartbeat goes stale (CLOACINA-T-1136).
            async fn claimed_by_a_previous_release_runner(dal: &DAL, event: &TaskReadyEvent) {
                use cloacina::database::schema::unified::task_executions;
                use diesel::prelude::*;

                let task_id = event.task_execution_id;
                let runner = UniversalUuid::new_v4();
                let at = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(120));
                let claimed: Result<usize, diesel::result::Error> =
                    cloacina::interact_on_backend!(dal, |conn| {
                        diesel::update(task_executions::table.find(task_id))
                            .set((
                                task_executions::claimed_by.eq(Some(runner)),
                                task_executions::heartbeat_at.eq(Some(at)),
                            ))
                            .execute(conn)
                    });
                assert_eq!(claimed.unwrap(), 1);
            }

            /// The row names replica A's dispatch, but its claim is a
            /// previous-release runner's, whose dispatch the row does not
            /// name. No replica waits for A's dispatch in its place: the
            /// sweeper sends the task again, once, and the report of that
            /// dispatch resolves it (CLOACINA-T-1136).
            #[tokio::test]
            async fn a_dispatch_recorded_under_another_claim_is_not_taken_over() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let event = waiting_task(&a.dal).await;
                let (first_row, first) = dispatched_then_replica_stops(&a, &event).await;
                claimed_by_a_previous_release_runner(&a.dal, &event).await;
                assert_eq!(
                    row(&a.dal, &event).await.fleet_dispatch_id,
                    first.dispatch_id
                );

                // What every replica runs.
                sweep(&b.dal).await;
                assert_eq!(
                    b.executor.take_over_stale_dispatches().await,
                    vec![],
                    "a replica took over the wait of a dispatch that is not its claim's"
                );
                let swept = row(&b.dal, &event).await;
                assert_eq!(swept.status, "Ready");
                assert_eq!(swept.recovery_attempts, 1);
                assert_eq!(swept.fleet_dispatch_id, None);
                scheduler_tick(&b, &event).await;

                let sent: Vec<_> = packets(&b, &event)
                    .await
                    .into_iter()
                    .filter(|(id, _)| *id != first_row)
                    .collect();
                assert_eq!(sent.len(), 1, "sent again once");
                let (_, again) = &sent[0];
                assert_eq!(
                    b.coordinator
                        .accept(&b.dal, event.task_execution_id, report(again, done()))
                        .await,
                    Ok(crate::fleet_coordinator::Accepted::Local)
                );
                let after = until_status(&b.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
                assert!(b.executor.take_over_stale_dispatches().await.is_empty());
            }

            #[tokio::test]
            async fn of_two_replicas_one_takes_over_the_dispatch() {
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let c = another_replica(&a);
                let event = waiting_task(&a.dal).await;
                let (_, first) = dispatched_then_replica_stops(&a, &event).await;

                let (by_b, by_c) = tokio::join!(
                    b.executor.take_over_stale_dispatches(),
                    c.executor.take_over_stale_dispatches()
                );
                assert_eq!(by_b.len() + by_c.len(), 1, "{by_b:?} {by_c:?}");
                let (winner, other) = if by_b.is_empty() { (&c, &b) } else { (&b, &c) };
                assert_eq!(winner.coordinator.pending_count(), 1);
                assert_eq!(other.coordinator.pending_count(), 0);

                // The report reaches the other replica: stored, then taken by
                // the winner's wait.
                assert_eq!(
                    other
                        .coordinator
                        .accept(&other.dal, event.task_execution_id, report(&first, done()))
                        .await,
                    Ok(crate::fleet_coordinator::Accepted::Stored)
                );
                // The winner's taken-over wait also calls `collect_stored` at
                // its start. On the shared-cache in-memory SQLite of this test,
                // a read of the inbox while that call deletes a row fails at
                // once with "database table is locked" (no busy wait): try
                // again.
                let mut tries = 0;
                loop {
                    match winner.coordinator.collect_stored(&winner.dal).await {
                        Ok(_) => break,
                        Err(e) if e.to_string().contains("locked") && tries < 50 => {
                            tries += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                        Err(e) => panic!("collect the stored report: {e}"),
                    }
                }
                let after = until_status(&a.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
                assert_eq!(packets(&a, &event).await.len(), 1);
            }

            // ── CLOACINA-T-1349: the database goes away during a dispatch ──

            /// Rename the task table away (`away = true`) or back. While it is
            /// away every read and write of a task row fails, as while the
            /// database is away.
            async fn tasks_away(db: &Database, away: bool) {
                use diesel::RunQueryDsl;
                let sql = if away {
                    "ALTER TABLE task_executions RENAME TO task_executions_away"
                } else {
                    "ALTER TABLE task_executions_away RENAME TO task_executions"
                };
                let conn = db.get_sqlite_connection().await.expect("connection");
                conn.interact(move |c| diesel::sql_query(sql).execute(c))
                    .await
                    .expect("interact")
                    .expect("rename");
            }

            /// Replica A dispatches the task, the agent takes the packet, and A waits for
            /// the report. Then the database goes away. A takeover pass of `during`
            /// fails, and A writes no claim heartbeat. The database comes back with A's
            /// heartbeat older than [`TAKEOVER_STALE_AFTER`]. A still waits. Returns A's
            /// dispatch, the row of the packet and the packet.
            async fn dispatched_then_database_away(
                a: &Stack,
                event: &TaskReadyEvent,
                during: &Stack,
            ) -> (
                tokio::task::JoinHandle<Result<ExecutionResult, DispatchError>>,
                i64,
                WorkPacket,
            ) {
                let executor = a.executor.clone();
                let dispatched = event.clone();
                let run = tokio::spawn(async move { executor.execute(dispatched).await });
                let mut sent = None;
                for _ in 0..400 {
                    if let Some(first) = packets(a, event).await.into_iter().next()
                        && row(&a.dal, event).await.started_at.is_some()
                    {
                        sent = Some(first);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let (row_id, packet) =
                    sent.expect("replica A sends the packet and stamps the start");
                a.dal
                    .delivery_outbox()
                    .mark_delivered(row_id)
                    .await
                    .unwrap();

                tasks_away(&a.db, true).await;
                assert!(
                    during
                        .executor
                        .take_over_stale_dispatches()
                        .await
                        .is_empty(),
                    "no takeover while the database is away"
                );
                tasks_away(&a.db, false).await;
                // The heartbeats that the outage stopped.
                age_claim(&a.dal, event, 120).await;
                assert!(!run.is_finished(), "replica A still waits for the report");
                (run, row_id, packet)
            }

            /// CLOACINA-T-1349, run 0b6a4fba of the standing deployment. After the outage,
            /// replica B takes over the wait of A's dispatch, while A still waits. The
            /// agent's report gets to A. The task must end, or the server must send it
            /// again. The task must not stay `Running` with no claim, where no sweep and
            /// no takeover finds it.
            #[tokio::test]
            async fn a_dispatch_taken_over_after_an_outage_ends_when_the_report_reaches_the_first_replica()
             {
                let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
                let a = stack_with(
                    RetryPolicy::builder().max_attempts(1).build(),
                    Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
                    limits,
                    host_target_triple(),
                )
                .await;
                let b = another_replica_with(&a, limits);
                let event = waiting_task(&a.dal).await;
                let (run, row_id, packet) = dispatched_then_database_away(&a, &event, &b).await;

                // The database is back: B's next takeover pass.
                let taken = b.executor.take_over_stale_dispatches().await;

                // The agent's report goes through the Service and reaches A.
                // Then the agent acks its packet.
                let accepted = a
                    .coordinator
                    .accept(&a.dal, event.task_execution_id, report(&packet, done()))
                    .await;
                a.dal.delivery_outbox().mark_acked(row_id).await.unwrap();
                let _ = run.await;

                // Each wait of the task ends: a wait on B at the time limit
                // plus the grace, then one poll of the late wait.
                let ends = Instant::now()
                    + limits.limit_for(None).result_wait()
                    + LATE_REPORT_POLL
                    + Duration::from_secs(10);
                while b.coordinator.pending_count() > 0 && Instant::now() < ends {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;

                // What every replica runs.
                sweep(&b.dal).await;
                let again = b.executor.take_over_stale_dispatches().await;

                let after = row(&a.dal, &event).await;
                assert!(
                    matches!(after.status.as_str(), "Completed" | "Failed" | "Ready"),
                    "the task is left {} with claim {:?} and dispatch {:?}: nothing ends it \
                     (takeover after the outage {taken:?}, report to A {accepted:?}, \
                     takeover at the end {again:?})",
                    after.status,
                    after.claimed_by,
                    after.fleet_dispatch_id
                );
            }

            /// CLOACINA-T-1349, run 67f7fccd of the standing deployment. After the outage,
            /// the takeover pass of replica A finds the claim heartbeat of its own
            /// dispatch old. A still waits for the report. The agent ran the task, and its
            /// report completes it.
            #[tokio::test]
            async fn after_an_outage_the_report_to_the_replica_that_still_waits_completes_the_task()
            {
                let a = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let event = waiting_task(&a.dal).await;
                let (mut run, row_id, packet) = dispatched_then_database_away(&a, &event, &a).await;

                // The database is back: A's own next takeover pass.
                let taken = a.executor.take_over_stale_dispatches().await;
                let first_wait = tokio::time::timeout(Duration::from_secs(2), &mut run).await;
                let first_wait_ended = first_wait.is_ok();

                // The agent's report reaches A; then the agent acks its packet.
                let accepted = a
                    .coordinator
                    .accept(&a.dal, event.task_execution_id, report(&packet, done()))
                    .await;
                a.dal.delivery_outbox().mark_acked(row_id).await.unwrap();
                if !first_wait_ended {
                    let _ = run.await;
                }

                let after = until_status(&a.dal, &event, "Completed").await;
                assert_eq!(
                    after.status, "Completed",
                    "the agent's success report does not complete the task: last error {:?} \
                     (takeover after the outage {taken:?}, first wait ended before the report: \
                     {first_wait_ended}, report {accepted:?})",
                    after.last_error
                );
                assert_eq!(after.attempt, 1);
            }

            /// CLOACINA-T-1349: a replica does not take over a dispatch that it still
            /// waits for. There is no outage, but the claim heartbeat of A's own dispatch
            /// is old (a stall). A's takeover pass renews it. The report completes the
            /// task through A's first wait.
            #[tokio::test]
            async fn a_replica_does_not_take_over_a_dispatch_it_still_waits_for() {
                let a = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let event = waiting_task(&a.dal).await;
                let executor = a.executor.clone();
                let dispatched = event.clone();
                let run = tokio::spawn(async move { executor.execute(dispatched).await });
                let mut sent = None;
                for _ in 0..400 {
                    if let Some(first) = packets(&a, &event).await.into_iter().next()
                        && row(&a.dal, &event).await.started_at.is_some()
                    {
                        sent = Some(first);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let (row_id, packet) =
                    sent.expect("replica A sends the packet and stamps the start");
                let claim = row(&a.dal, &event).await.claimed_by;
                age_claim(&a.dal, &event, 120).await;

                assert_eq!(
                    a.executor.take_over_stale_dispatches().await,
                    vec![],
                    "A took over its own dispatch"
                );
                let renewed = row(&a.dal, &event).await;
                assert_eq!(renewed.claimed_by, claim, "the claim stays A's");
                let age = chrono::Utc::now() - renewed.heartbeat_at.expect("a claim heartbeat").0;
                assert!(
                    age < chrono::Duration::seconds(10),
                    "the claim heartbeat is renewed: {age}"
                );
                assert!(!run.is_finished(), "A's first wait goes on");

                assert_eq!(
                    a.coordinator
                        .accept(&a.dal, event.task_execution_id, report(&packet, done()))
                        .await,
                    Ok(crate::fleet_coordinator::Accepted::Local)
                );
                a.dal.delivery_outbox().mark_acked(row_id).await.unwrap();
                let _ = run.await;
                let after = until_status(&a.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
                assert_eq!(after.attempt, 1);
            }

            /// CLOACINA-T-1349: after a database outage, no takeover occurs until the hold
            /// ends. Then the dispatch of a replica that really stopped gets a takeover,
            /// and its report completes the task. The hold is short here; the server's
            /// hold is [`TAKEOVER_STALE_AFTER`].
            #[tokio::test]
            async fn after_an_outage_the_takeover_holds_then_takes_over_a_stopped_replica() {
                let hold = Duration::from_secs(1);
                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica_with_hold(&a, FleetTaskTimeLimits::default(), hold);
                let event = waiting_task(&a.dal).await;
                let (_, first) = dispatched_then_replica_stops(&a, &event).await;

                tasks_away(&a.db, true).await;
                assert!(b.executor.take_over_stale_dispatches().await.is_empty());
                tasks_away(&a.db, false).await;

                // The database is back: the hold starts, nothing is taken.
                let first_hold = Instant::now();
                assert!(
                    b.executor.take_over_stale_dispatches().await.is_empty(),
                    "taken over at once after the outage"
                );
                tokio::time::sleep(Duration::from_millis(400)).await;
                assert!(
                    b.executor.take_over_stale_dispatches().await.is_empty(),
                    "taken over during the hold"
                );
                let held = row(&a.dal, &event).await;
                assert_eq!(held.status, "Running");
                assert_eq!(held.fleet_dispatch_id, first.dispatch_id);

                // A failure during the hold starts it again: past the end of
                // the first hold, nothing is taken yet.
                tasks_away(&a.db, true).await;
                assert!(b.executor.take_over_stale_dispatches().await.is_empty());
                tasks_away(&a.db, false).await;
                let second_hold = Instant::now();
                assert!(b.executor.take_over_stale_dispatches().await.is_empty());
                tokio::time::sleep(Duration::from_millis(700)).await;
                if first_hold.elapsed() > hold && second_hold.elapsed() < hold {
                    assert!(
                        b.executor.take_over_stale_dispatches().await.is_empty(),
                        "the failure during the hold did not start it again"
                    );
                }

                // After the hold: A stopped, so B takes over its wait.
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert!(second_hold.elapsed() > hold);
                assert_eq!(
                    b.executor.take_over_stale_dispatches().await,
                    vec![(event.task_execution_id, Takeover::Waiting)]
                );
                assert_eq!(
                    b.coordinator
                        .accept(&b.dal, event.task_execution_id, report(&first, done()))
                        .await,
                    Ok(crate::fleet_coordinator::Accepted::Local)
                );
                let after = until_status(&b.dal, &event, "Completed").await;
                assert_eq!(after.status, "Completed");
                assert_eq!(after.attempt, 1);
                assert_eq!(after.recovery_attempts, 0);
            }
        }

        // ── CLOACINA-T-1172: the one-time secret keys of the agent ──────────

        mod secret_keys {
            use super::*;
            use cloacina::security::{AgentKeyPool, InMemorySecretResolver};
            use std::collections::{BTreeMap, BTreeSet, HashMap};

            /// Resolves the one secret `db` for any scope that may read it.
            struct OneSecret;

            #[async_trait]
            impl FleetSecretResolverFactory for OneSecret {
                async fn resolver_for(
                    &self,
                    _tenant: &str,
                    _package: &str,
                    allowed: &BTreeSet<String>,
                ) -> Option<Arc<dyn cloacina::SecretResolver>> {
                    if !allowed.contains("db") {
                        return None;
                    }
                    let mut fields = BTreeMap::new();
                    fields.insert("password".to_string(), "pw-1".to_string());
                    Some(Arc::new(InMemorySecretResolver::new(HashMap::from([(
                        "db".to_string(),
                        fields,
                    )]))))
                }
            }

            /// [`stack`] whose package declares the secret `db`, with an
            /// executor that resolves it. The task has no retry: a failed
            /// attempt fails the run. The agent's pool is empty.
            async fn secret_stack() -> Stack {
                use cloacina::database::schema::unified::workflow_packages;
                use diesel::prelude::*;

                let base = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let document = serde_json::json!({
                    "format_version": 1,
                    "declared_secrets": ["db"],
                })
                .to_string();
                let declared: Result<usize, diesel::result::Error> =
                    cloacina::interact_on_backend!(base.dal, |conn| {
                        diesel::update(
                            workflow_packages::table
                                .filter(workflow_packages::package_name.eq("full_pkg")),
                        )
                        .set(workflow_packages::metadata_document.eq(Some(document)))
                        .execute(conn)
                    });
                assert_eq!(declared.unwrap(), 1);

                let executor = Arc::new(
                    FleetExecutor::new(
                        base.dal.clone(),
                        base.dal.clone(),
                        Arc::new(AgentRegistry::new(base.db.clone(), Duration::from_secs(60))),
                        base.coordinator.clone(),
                        cloacina::delivery::WakeHandle::default(),
                        TaskResultHandler::new(
                            base.dal.clone(),
                            Arc::new(std::sync::atomic::AtomicU64::new(0)),
                            Arc::new(std::sync::atomic::AtomicU64::new(0)),
                            None,
                        ),
                        base.runtime.clone(),
                    )
                    .with_secret_resolver_factory(Arc::new(OneSecret)),
                );
                Stack {
                    dal: base.dal,
                    coordinator: base.coordinator,
                    executor,
                    db: base.db,
                    runtime: base.runtime,
                }
            }

            /// A `Ready` task on attempt 1 whose run binds the secret `db`.
            async fn secret_task(dal: &DAL) -> TaskReadyEvent {
                let mut initial = Context::<serde_json::Value>::new();
                initial
                    .insert("__cloacina_secret_refs__", serde_json::json!({"db": "db"}))
                    .unwrap();
                let context_id = dal.context().create(&initial).await.unwrap();
                let workflow_id = dal
                    .workflow_execution()
                    .create(NewWorkflowExecution {
                        workflow_name: "full_wf".into(),
                        workflow_version: "1.0.0".into(),
                        status: "Pending".into(),
                        context_id,
                    })
                    .await
                    .unwrap()
                    .id;
                let task_id = dal
                    .task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: workflow_id,
                        task_name: TASK.into(),
                        status: "Ready".into(),
                        attempt: 1,
                        max_attempts: 1,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap()
                    .id;
                TaskReadyEvent::new(task_id, workflow_id, TASK.to_string(), 1)
            }

            /// The agent has no key: the task waits with its attempt kept and the
            /// reason `secret_keys`, and the server sends nothing. Before this fix, the
            /// attempt failed (the error said that the pool was empty), and the run
            /// failed too.
            #[tokio::test]
            async fn a_task_whose_agent_has_no_key_waits_with_its_attempt() {
                let stack = secret_stack().await;
                let event = secret_task(&stack.dal).await;

                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");

                let after = row(&stack.dal, &event).await;
                assert_eq!(after.status, "Ready", "the task waits; it did not fail");
                assert_eq!(after.attempt, 1, "a wait for a key uses no attempt");
                assert_eq!(after.last_error, None, "a wait is not an error");
                assert_eq!(after.claimed_by, None, "the claim is released");
                assert_eq!(after.started_at, None);
                assert_eq!(
                    after.wait_reason.as_deref(),
                    Some(TaskWaitReason::SECRET_KEYS)
                );
                assert!(
                    after
                        .wait_message
                        .as_deref()
                        .is_some_and(|m| m.contains(AGENT)),
                    "{:?}",
                    after.wait_message
                );
                assert!(
                    after.retry_at.is_some_and(|at| at.0 > chrono::Utc::now()),
                    "the next dispatch try is delayed"
                );
                let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
                assert!(
                    stack
                        .dal
                        .delivery_outbox()
                        .list_open_for_recipient(&recipient, 10)
                        .await
                        .unwrap()
                        .is_empty(),
                    "no work packet is sent without its secrets"
                );
                // The placement is taken back: the agent's slot is free.
                assert!(
                    stack
                        .dal
                        .task_execution()
                        .fleet_placements()
                        .await
                        .unwrap()
                        .is_empty()
                );
            }

            /// The agent posts keys through another replica. The next try takes one key,
            /// wraps the secret to it, and the task completes on attempt 1. The key is no
            /// longer in the pool.
            #[tokio::test]
            async fn a_key_posted_through_another_replica_serves_the_next_try() {
                let stack = secret_stack().await;
                let event = secret_task(&stack.dal).await;
                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");
                assert_eq!(row(&stack.dal, &event).await.status, "Ready");

                let mut agent_pool = AgentKeyPool::new();
                let other_replica = AgentRegistry::new(stack.db.clone(), Duration::from_secs(60));
                assert_eq!(
                    other_replica
                        .replenish_secret_keys(AGENT, agent_pool.mint(1))
                        .await
                        .unwrap(),
                    1
                );

                let executor = stack.executor.clone();
                let dispatched = event.clone();
                let run = tokio::spawn(async move { executor.execute(dispatched).await });
                let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
                let mut packet = None;
                for _ in 0..400 {
                    let open = stack
                        .dal
                        .delivery_outbox()
                        .list_open_for_recipient(&recipient, 10)
                        .await
                        .unwrap_or_default();
                    if let Some(push) = open.into_iter().next() {
                        packet = Some(serde_json::from_slice::<WorkPacket>(&push.payload).unwrap());
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let packet = packet.expect("the work packet is sent");
                let key_id = packet.secret_key_id.clone().expect("a key is named");
                assert_eq!(packet.wrapped_secrets.len(), 1);
                assert!(!packet.wrapped_secrets[0].ciphertext_b64.contains("pw-1"));
                assert!(
                    agent_pool.take(&key_id).is_some(),
                    "the secret is wrapped to the agent's key"
                );
                assert_eq!(
                    stack.dal.fleet_agent_keys().count(AGENT).await.unwrap(),
                    0,
                    "the key is used once"
                );

                agent_reports(
                    &stack,
                    &event,
                    0,
                    AgentOutcome::Success {
                        context: serde_json::json!({}),
                    },
                )
                .await;
                run.await.unwrap().expect("the dispatch returns a result");
                let after = row(&stack.dal, &event).await;
                assert_eq!(after.status, "Completed");
                assert_eq!(after.attempt, 1);
            }
        }

        // ── CLOACINA-T-1440: the exits of a dispatch before the packet ───────
        //
        // Each exit of `execute` before the enqueue sends no work packet and
        // releases the claim of the executor.

        mod early_exits {
            use super::*;

            /// A `Ready` task on attempt 1 named `task_name`, with the
            /// initial context `context` when it is `Some`.
            async fn task_named(
                dal: &DAL,
                task_name: &str,
                context: Option<Context<serde_json::Value>>,
            ) -> TaskReadyEvent {
                let context_id = match context {
                    Some(context) => dal.context().create(&context).await.unwrap(),
                    None => None,
                };
                let workflow_id = dal
                    .workflow_execution()
                    .create(NewWorkflowExecution {
                        workflow_name: "full_wf".into(),
                        workflow_version: "1.0.0".into(),
                        status: "Pending".into(),
                        context_id,
                    })
                    .await
                    .unwrap()
                    .id;
                let task_id = dal
                    .task_execution()
                    .create(NewTaskExecution {
                        workflow_execution_id: workflow_id,
                        task_name: task_name.into(),
                        status: "Ready".into(),
                        attempt: 1,
                        max_attempts: 1,
                        trigger_rules: r#"{"type":"Always"}"#.into(),
                        task_configuration: "{}".into(),
                    })
                    .await
                    .unwrap()
                    .id;
                TaskReadyEvent::new(task_id, workflow_id, task_name.to_string(), 1)
            }

            async fn packets_sent(stack: &Stack) -> usize {
                let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
                stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap()
                    .len()
            }

            /// The executor skips a task that another runner claimed. The claim
            /// stays with that runner, and the executor sends nothing.
            #[tokio::test]
            async fn a_task_claimed_by_another_runner_is_not_sent() {
                use cloacina::dal::unified::task_execution::RunnerClaimResult;
                let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let event = waiting_task(&stack.dal).await;
                let other_runner = UniversalUuid::new_v4();
                assert!(matches!(
                    stack
                        .dal
                        .task_execution()
                        .claim_for_runner(event.task_execution_id, other_runner)
                        .await
                        .unwrap(),
                    RunnerClaimResult::Claimed
                ));

                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");

                let after = row(&stack.dal, &event).await;
                assert_eq!(after.status, "Ready");
                assert_eq!(after.attempt, 1);
                assert_eq!(after.claimed_by, Some(other_runner));
                assert_eq!(after.started_at, None);
                assert_eq!(packets_sent(&stack).await, 0);
            }

            /// A task that no loaded task names fails its attempt with the
            /// default retry policy. The attempt counts, and the task is
            /// `Ready` for its retry. The executor sends nothing and releases
            /// the claim.
            async fn assert_attempt_failed_with_a_retry(stack: &Stack, event: &TaskReadyEvent) {
                let after = row(&stack.dal, event).await;
                assert_eq!(after.status, "Ready");
                assert_eq!(after.attempt, 2, "the failed attempt counts");
                assert!(after.retry_at.is_some(), "the retry has a time");
                assert_eq!(after.started_at, None);
                assert_eq!(after.wait_reason, None, "a failure is not a wait");
                assert_eq!(after.claimed_by, None, "the claim is released");
                assert_eq!(packets_sent(stack).await, 0);
            }

            /// A task name that does not parse fails its attempt.
            #[tokio::test]
            async fn a_task_name_that_does_not_parse_fails_the_attempt() {
                let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let event = task_named(&stack.dal, "not a namespace", None).await;

                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");

                assert_attempt_failed_with_a_retry(&stack, &event).await;
            }

            /// A task of a package with no built artifact fails its attempt.
            #[tokio::test]
            async fn a_task_of_a_package_with_no_artifact_fails_the_attempt() {
                let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let event =
                    task_named(&stack.dal, "public::missing_pkg::full_wf::long_task", None).await;

                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");

                assert_attempt_failed_with_a_retry(&stack, &event).await;
            }

            /// A task of a tenant with no agent waits with its attempt kept and
            /// a recorded reason. The executor sends nothing, and no placement
            /// stays.
            #[tokio::test]
            async fn a_task_with_no_eligible_agent_waits_with_its_attempt() {
                let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let event =
                    task_named(&stack.dal, "other::full_pkg::full_wf::long_task", None).await;

                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");

                let after = row(&stack.dal, &event).await;
                assert_eq!(after.status, "Ready", "the task waits; it did not fail");
                assert_eq!(after.attempt, 1, "a wait uses no attempt");
                assert_eq!(after.last_error, None, "a wait is not an error");
                assert!(after.wait_reason.is_some(), "the task row records why");
                assert_ne!(
                    after.wait_reason.as_deref(),
                    Some(TaskWaitReason::PLUGIN_INTERFACE)
                );
                assert!(
                    after.retry_at.is_some_and(|at| at.0 > chrono::Utc::now()),
                    "the next dispatch try is delayed"
                );
                assert_eq!(after.claimed_by, None, "the claim is released");
                assert_eq!(packets_sent(&stack).await, 0);
                assert!(
                    stack
                        .dal
                        .task_execution()
                        .fleet_placements()
                        .await
                        .unwrap()
                        .is_empty()
                );
            }

            /// A run that binds a secret that the package does not declare
            /// fails the attempt. The executor sends nothing, and no placement
            /// stays.
            #[tokio::test]
            async fn a_secret_outside_the_grant_fails_the_attempt() {
                let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
                let mut initial = Context::<serde_json::Value>::new();
                initial
                    .insert("__cloacina_secret_refs__", serde_json::json!({"db": "db"}))
                    .unwrap();
                let event = task_named(&stack.dal, TASK, Some(initial)).await;

                stack
                    .executor
                    .execute(event.clone())
                    .await
                    .expect("the dispatch returns");

                let after = row(&stack.dal, &event).await;
                assert_eq!(after.status, "Failed");
                assert!(
                    after
                        .last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("secret not granted")),
                    "{:?}",
                    after.last_error
                );
                assert_eq!(after.claimed_by, None, "the claim is released");
                assert_eq!(packets_sent(&stack).await, 0);
            }
        }
    }

    // Agent selection / tenant isolation tests (CLOACINA-T-0817) moved to
    // `crate::agent_registry` alongside `select_fleet_agent` (CLOACINA-T-0916).
}
