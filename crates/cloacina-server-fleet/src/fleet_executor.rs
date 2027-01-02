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
//! - **Agent selection**: `crate::agent_registry::select_fleet_agent`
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
//!   no agent is eligible, the task row records why, and the task waits. When
//!   the package needs a new build and none can come, the task fails at once.

use cloacina::registry::PackageTaskSettings;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cloacina::dal::unified::workflow_execution::StoppedDispatch;
use cloacina::dal::unified::workflow_packages::DispatchPackage;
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
use cloacina_service_dal::FleetAgent;
use cloacina_service_dal::workflow_secret_refs::WorkflowSecretRef;
use std::collections::BTreeSet;
use tracing::{debug, info, warn};

use crate::agent_registry::{
    AgentRegistry, InterfaceMiss, TaskDemand, fleet_load, interface_miss, over_committed,
    select_fleet_agent,
};
use crate::fleet_coordinator::FleetCoordinator;
use cloacina_service_dal::ServiceDal;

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
    ///
    /// # Errors
    ///
    /// Returns a message when a value is zero, the maximum is above `u32::MAX`
    /// seconds, or the default is above the maximum.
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
// Cognitive complexity 35 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn send_cancel(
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

/// Stops the dispatches that a cancel of their runs ended (CLOACINA-T-1166).
/// The server stops its wait for each result at once. It tells each agent to
/// stop the task ([`send_cancel`]). `outbox_dal` has the global outbox.
pub async fn stop_dispatches(
    coordinator: &FleetCoordinator,
    outbox_dal: &cloacina::dal::DAL,
    delivery_wake: &cloacina::delivery::WakeHandle,
    tenant_id: &str,
    stopped: &[StoppedDispatch],
    reason: &str,
) {
    for dispatch in stopped {
        coordinator.cancel(dispatch.task_execution_id);
        send_cancel(
            outbox_dal,
            delivery_wake,
            &dispatch.task_execution_id.0.to_string(),
            dispatch.packet_row_id,
            &dispatch.agent_id,
            Some(tenant_id.to_string()),
            &dispatch.dispatch_id,
            reason,
        )
        .await;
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
///
/// # Errors
///
/// Returns `(name, refusal text)` for the first workflow secret that the
/// task may get but whose package list does not name `package`.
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

/// The `TaskExecutor` of the fleet. It sends each task to a remote agent
/// through the admin outbox, and writes the result with `TaskResultHandler`.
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
    /// Makes the executor with its name `fleet`, a new instance id, and the
    /// default time limits.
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

    /// The task has its place on an agent, but the executor cannot make its
    /// packet now. The agent has no one-time key for the secrets, or the executor
    /// cannot read the pool (CLOACINA-T-1172) or the build for the agent
    /// (CLOACINA-T-1793). This takes the placement back and puts the task back in
    /// the queue with its attempt kept, as a wait for capacity does. The start has no stamp yet, so the task is still
    /// `Ready`.
    async fn defer_placed(&self, event: &TaskReadyEvent, why: &TaskWaitReason) -> ExecutionResult {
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
    // Cognitive complexity 35 (limit 25), 7 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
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
    /// execution stays `Pending` until the agent reports. The write is
    /// `Pending` to `Running` only: a pause or a cancel that came after the
    /// scheduler chose this task stays (CLOACINA-T-1633). The function logs
    /// a failed write.
    async fn mark_workflow_running(&self, event: &TaskReadyEvent) {
        if let Err(e) = self
            .dal
            .workflow_execution()
            .mark_running(event.workflow_execution_id)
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
        let runnable_triples = self.runnable_triples(run, &pinned).await?;
        let agent = self.place_on_agent(run, &pinned, &runnable_triples).await?;
        // CLOACINA-T-1045: the task has its place on an agent. The next
        // dispatch of the scheduler pass may now look for its own. (A
        // dispatch that ends before this point releases its turn when it
        // returns.)
        run.event.admission.release();

        let (context, dependencies) = self.build_input_context(run, &pinned).await?;
        let artifact = self
            .artifact_for_agent(run, &pinned, &agent.target_triple)
            .await?;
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
                Some(&dependencies),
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
    ///
    /// After a failed read, the targets are unknown. They are not "only the
    /// primary build" (CLOACINA-T-1793): the task waits for the next try.
    async fn runnable_triples(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
    ) -> Result<Option<Vec<String>>, ExecutionResult> {
        if pinned.interpreted() {
            return Ok(pinned.package.python_platforms.clone());
        }
        let read = self
            .dal
            .workflow_packages()
            .get_artifact_triples_for_package(
                &pinned.namespace.package_name,
                &pinned.package.version,
            )
            .await;
        match read {
            Ok(mut triples) => {
                triples.push(pinned.primary_target.clone());
                Ok(Some(triples))
            }
            Err(e) => {
                warn!(
                    task_id = %run.event.task_execution_id,
                    error = %e,
                    "fleet: could not read the platforms of the package; the task waits"
                );
                let why = TaskWaitReason::new(
                    TaskWaitReason::DISPATCH_RETRY,
                    "the server could not read the platforms of the package; it tries again",
                );
                Err(self.defer_for_capacity(run.event, &why).await)
            }
        }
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
    /// A task whose package needs a new build waits for it, or fails: see
    /// [`interface_miss`].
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
        let mut reason = crate::agent_registry::wait_reason(
            snapshot,
            &pinned.task_tenant,
            runnable_triples,
            &demand,
            package_interface,
        );
        if reason.code == TaskWaitReason::PLUGIN_INTERFACE {
            match interface_miss(&reason.message, &pinned.package) {
                InterfaceMiss::WaitForAgent => {}
                InterfaceMiss::WaitForBuild(message) => reason.message = message,
                InterfaceMiss::Fail(message) => {
                    return self.fail_for_plugin_interface(run, pinned, message).await;
                }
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

    /// CLOACINA-T-1085: no agent and no new build can run the package. The task
    /// fails at once with `message` and gets no retry.
    async fn fail_for_plugin_interface(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        message: String,
    ) -> ExecutionResult {
        warn!(
            task_id = %run.event.task_execution_id,
            package = %pinned.namespace.package_name,
            "fleet: the task fails: {message}"
        );
        let no_retries = RetryPolicy {
            max_attempts: 0,
            ..pinned.retry_policy.clone()
        };
        self.fail(run, &no_retries, message).await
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
    ///
    /// Gives the dependencies too. The report of the agent needs them
    /// ([`reconcile_report`](Self::reconcile_report)).
    async fn build_input_context(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
    ) -> Result<(serde_json::Value, Vec<TaskNamespace>), ExecutionResult> {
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
            Ok(context) => Ok((context_to_json(&context), dependencies)),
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
    ///
    /// After a failed read, the task waits for the next try (CLOACINA-T-1793).
    /// The primary build can be for a different target. The agent refuses it, and
    /// the refusal uses a retry attempt.
    async fn artifact_for_agent(
        &self,
        run: &Dispatch<'_>,
        pinned: &PinnedTask,
        agent_triple: &str,
    ) -> Result<ArtifactRef, ExecutionResult> {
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
                Ok(None) => (
                    pinned.package.content_hash.clone(),
                    pinned.primary_target.clone(),
                ),
                Err(e) => {
                    let why = TaskWaitReason::new(
                        TaskWaitReason::DISPATCH_RETRY,
                        "the server could not read the build of the package for the agent; \
                         it tries again",
                    );
                    warn!(
                        task_id = %run.event.task_execution_id,
                        error = %e,
                        "fleet: could not read the build for the agent; the task waits"
                    );
                    return Err(self.defer_placed(run.event, &why).await);
                }
            }
        };
        Ok(ArtifactRef {
            fetch_url: format!("/v1/agent/artifact/{}", digest),
            digest,
            build_target_triple,
        })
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
            Err(SecretWrapError::Wait(why)) => Err(self.defer_placed(run.event, &why).await),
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
                        .mark_started_by(event.task_execution_id, Some(self.instance_id))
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

    async fn stop_dispatches(&self, stopped: &[StoppedDispatch], reason: &str) {
        let tenant_id = self.dal.database.schema().unwrap_or("public");
        stop_dispatches(
            &self.coordinator,
            &self.outbox_dal,
            &self.delivery_wake,
            tenant_id,
            stopped,
            reason,
        )
        .await;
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
// Cognitive complexity 32 (limit 25), 11 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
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
    // Cognitive complexity 29 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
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
    // Cognitive complexity 28 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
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
    // Cognitive complexity 46 (limit 25), 18 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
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
                let dependencies = self
                    .dependencies_in_run(task.workflow_execution_id, &namespace)
                    .await;
                self.reconcile_report(
                    &event,
                    &claimed_task,
                    &retry_policy,
                    start,
                    &agent_id,
                    None,
                    task.artifact_fetch_wait_since,
                    dependencies.as_deref(),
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
    /// `dependencies` are those of the pinned version.
    #[allow(clippy::too_many_arguments)]
    // Cognitive complexity 43 (limit 25), 15 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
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
        dependencies: Option<&[TaskNamespace]>,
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
            AgentOutcome::Success {
                context,
                removed_keys,
            } => match value_to_context(context) {
                Ok(mut c) => {
                    c.take_out(removed_keys);
                    Ok(c)
                }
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
        let input = match dependencies {
            Some(dependencies) if outcome.is_ok() => {
                self.input_of(claimed_task, dependencies).await
            }
            _ => None,
        };
        self.result_handler
            .handle_outcome_of(
                input,
                event,
                claimed_task,
                outcome,
                retry_policy,
                start.elapsed(),
            )
            .await
    }

    /// The dependencies of `task` in the version that the run pins, as
    /// [`build_input_context`](Self::build_input_context) finds them. `None`
    /// when a read fails: the dependencies of a different version are no help.
    async fn dependencies_in_run(
        &self,
        run: UniversalUuid,
        task: &TaskNamespace,
    ) -> Option<Vec<TaskNamespace>> {
        let packages = self.dal.workflow_packages();
        let pin = packages.get_execution_pin(run, &task.package_name).await;
        let listed = match pin {
            Ok(Some(pin)) => {
                packages
                    .task_dependencies_in_version(pin.package_id.0, task)
                    .await
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        };
        listed
            .inspect_err(|e| {
                warn!(
                    task = %task,
                    error = %e,
                    "fleet: could not read the dependencies of the task; its result has no \
                     record of its changes"
                );
            })
            .ok()?
            .or_else(|| {
                let loaded = self.runtime.get_task(task)?;
                Some(loaded.dependencies().to_vec())
            })
    }

    /// The input that the task got, merged again (CLOACINA-T-1723). The
    /// executor does not keep it while the agent works. A replica can wait for
    /// many tasks, and the replica that dispatched the task can stop. With
    /// `None`, the server saves the result with no record of the changes.
    async fn input_of(
        &self,
        claimed_task: &ClaimedTask,
        dependencies: &[TaskNamespace],
    ) -> Option<cloacina::executor::TaskInput> {
        self.context_builder
            .input(claimed_task, dependencies)
            .await
            .inspect_err(|e| {
                warn!(
                    task_id = %claimed_task.task_execution_id,
                    error = %e,
                    "fleet: could not read the input of the task again; its result has no \
                     record of its changes"
                );
            })
            .ok()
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
mod tests;
