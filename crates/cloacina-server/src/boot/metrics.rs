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

//! The Prometheus recorder of the server and the descriptions of its metrics.

use anyhow::{Context, Result};

/// Installs the global Prometheus recorder and describes each metric of the
/// server.
///
/// # Errors
///
/// It gives an error when the process has a recorder already.
pub(crate) fn install() -> Result<metrics_exporter_prometheus::PrometheusHandle> {
    // Initialize Prometheus metrics recorder
    let metrics_builder = metrics_exporter_prometheus::PrometheusBuilder::new();
    let metrics_handle = metrics_builder
        .install_recorder()
        .context("Failed to install Prometheus metrics recorder")?;

    // Register metric descriptions
    describe_run_metrics();
    describe_executor_metrics();
    describe_graph_metrics();
    describe_delivery_metrics();
    describe_fleet_metrics();
    describe_agent_metrics();
    describe_persist_and_context_metrics();
    Ok(metrics_handle)
}

/// Describes the metrics of runs, tasks, API requests and logins.
fn describe_run_metrics() {
    metrics::describe_counter!(
        "cloacina_workflows_total",
        "Total workflow executions by status, reason, workflow and tenant. \
         reason is `ok` on success, or a bounded failure category \
         (currently `dependency_failed`) on failure. workflow is the workflow \
         name, at most 100 names per tenant and `other` after that. tenant is \
         the tenant schema (`public` for the default one)."
    );
    metrics::describe_counter!(
        "cloacina_tasks_total",
        "Total task attempts by status, reason, workflow and tenant, counted \
         where the result is written, for the in-process and the fleet \
         executor. status is `completed`, `failed` or `retried`. \
         reason is `ok` on success, or one of the bounded failure categories: \
         `task_error`, `timeout`, `validation_failed`, `infrastructure`, \
         `context_load_failed`, `context_too_large`, `task_not_found`, \
         `claim_lost`, `unknown`. \
         workflow and tenant are as on `cloacina_workflows_total`."
    );
    metrics::describe_counter!(
        "cloacina_audit_write_errors_total",
        "Total audit rows that could not be written to `audit_events`. The \
         action itself still ran; its audit row is missing."
    );
    metrics::describe_counter!(
        "cloacina_api_requests_total",
        "Total API requests by HTTP method and response status code"
    );
    metrics::describe_counter!(
        "cloacina_auth_login_attempts_total",
        "Total local-login attempts (CLOACI-T-0923). `outcome` is bounded: \
         `ok` (password verified, key minted), `denied` (unknown user, wrong \
         password, or disabled account — deliberately indistinguishable), or \
         `throttled` (refused before the password check because a throttle key \
         was locked). A sustained `denied` rate is the credential-stuffing \
         signal; `throttled` shows the defense engaging."
    );
    metrics::describe_counter!(
        "cloacina_auth_login_lockouts_total",
        "Total local-login lockouts, counted once on the lock edge rather than \
         once per refused attempt (CLOACI-T-0923). `scope` is bounded to \
         `username` | `ip`. Pairs with the `auth.login.lockout` audit event."
    );
    metrics::describe_histogram!(
        "cloacina_api_request_duration_seconds",
        "API request handler duration by HTTP method and response status code"
    );
    metrics::describe_histogram!(
        "cloacina_workflow_duration_seconds",
        "Workflow execution duration"
    );
    metrics::describe_histogram!(
        "cloacina_task_duration_seconds",
        "Task attempt duration, from the start of the dispatch to the result, \
         for the in-process and the fleet executor. A fleet task includes \
         the hand-off to the agent and the wait for its report."
    );
    metrics::describe_gauge!(
        "cloacina_active_workflows",
        "Workflow executions in Pending or Running state, by tenant. Read \
         from the database on each scheduler tick."
    );
    metrics::describe_gauge!(
        "cloacina_active_tasks",
        "Task executions in Running state, by tenant. Read from the database \
         on each scheduler tick."
    );
    metrics::describe_gauge!(
        "cloacina_waiting_tasks",
        "Tasks that wait for capacity, by tenant, agent pool (a task with \
         no pool is in `default`) and workflow priority (`priority`, 0 to \
         10, as stored on the task): status Ready and past \
         their `waiting_since`. Read from the database every 5 seconds. A \
         task that is put off because no agent had a free slot is counted \
         the whole time. A task in a retry backoff is not counted until the \
         retry is due."
    );
    metrics::describe_gauge!(
        "cloacina_oldest_waiting_task_age_seconds",
        "Seconds since the oldest waiting task began to wait \
         (`waiting_since`), by tenant, agent pool and workflow priority; 0 \
         when no task waits. Read with \
         `cloacina_waiting_tasks`."
    );
    metrics::describe_gauge!(
        "cloacina_schedule_lag_seconds",
        "Seconds since the oldest due time (`next_run_at`) of the enabled, \
         not paused cron schedules, by tenant; 0 when no schedule is due. \
         Set every second by the cron scheduler."
    );
    metrics::describe_gauge!(
        "cloacina_scheduler_runs_failing_readiness",
        "Active workflow executions whose task readiness update failed on \
         the last scheduler pass, by tenant (CLOACINA-T-1253). Such a run \
         does not move on; the other runs of the pass do. Set on every pass."
    );
}

/// Describes the metrics of the task executor and the graph supervisor.
fn describe_executor_metrics() {
    metrics::describe_counter!(
        "cloacina_scheduler_claim_attempts_total",
        "Total task claim attempts by the executor. outcome is `claimed` (claim succeeded), \
         `contended` (another runner already held the claim), `error` (the claim query \
         failed; the task stays Ready for the next tick), or `empty` (scheduler tick \
         found no ready tasks to dispatch)."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_heartbeat_writes_total",
        "Total successful heartbeat writes by the executor's per-task heartbeat loop. \
         Failed heartbeats are recorded only in logs."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_stale_claims_swept_total",
        "Total stale claims released by the stale-claim sweeper. Each increment \
         corresponds to one task whose runner heartbeat had expired and was reset to Ready."
    );
    metrics::describe_counter!(
        "cloacina_supervisor_restarts_total",
        "Total computation-graph supervisor restarts. Labels: graph (graph name), \
         component (`reactor` or accumulator name), reason \
         (`panic` | `error` | `shutdown_timeout`). `shutdown_timeout` is emitted \
         from the graceful-shutdown path; the supervision loop only observes \
         `panic` (JoinError::is_panic) and `error` (any other terminated handle)."
    );
    metrics::describe_gauge!(
        "cloacina_component_health",
        "Current computation-graph component health, expressed as a one-of \
         indicator. For each (graph, component) tuple the gauge is `1` on the \
         component's current state and `0` on every other state. State label is \
         bounded: `healthy | degraded | starting | stopped | crashed`. \
         Re-emitted every supervisor tick from the existing ReactorHealth / \
         AccumulatorHealth watch channels (projected via `as_state_label()`)."
    );
}

/// Describes the metrics of accumulators, reactors and WebSocket endpoints.
fn describe_graph_metrics() {
    metrics::describe_counter!(
        "cloacina_accumulator_events_total",
        "Total events processed by computation-graph accumulators. \
         `kind` is bounded to `passthrough | stream | polling | batch`; \
         `graph` is the deployed graph name (or `embedded` for runtimes \
         without a DAL); `accumulator` is the declared accumulator name."
    );
    metrics::describe_histogram!(
        "cloacina_accumulator_emit_duration_seconds",
        "End-to-end emit latency for each accumulator event: time from the \
         event arriving on the merge channel through `process()` + boundary \
         send + checkpoint persistence."
    );
    metrics::describe_gauge!(
        "cloacina_accumulator_buffer_depth",
        "Current internal buffer size for buffered accumulators. Meaningful \
         for `batch` and stateful `stream` kinds; `passthrough` and `polling` \
         emit `0` from runtime startup so dashboards see a stable series \
         per (graph, accumulator)."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_checkpoint_writes_total",
        "Total successful checkpoint writes via `CheckpointHandle::save` or \
         `persist_boundary`. Failed writes are recorded in logs and do not \
         increment this counter."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_events_dropped_total",
        "Events an accumulator dropped because it could not read them as its \
         event type (CLOACINA-T-1210). `kind` is `passthrough | stream | \
         batch`; each drop also writes a warn log with the error."
    );
    metrics::describe_counter!(
        "cloacina_reactor_fires_total",
        "Total reactor fires (graph executions). `strategy` ∈ \
         `when_any | when_all | sequential` — projects the two-axis \
         (criteria × input_strategy) design onto a single bounded label."
    );
    metrics::describe_counter!(
        "cloacina_reactor_firings_total",
        "Total `reactor_firings` rows written by the reactor on each \
         fire (CLOACI-I-0100 / T-0599). One row per fire feeds the \
         subscription poller; this counter mirrors successful row \
         writes only — DAL failures land in logs."
    );
    metrics::describe_counter!(
        "cloacina_reactor_firings_pruned_total",
        "Total `reactor_firings` rows deleted by the unified scheduler's \
         TTL prune sweep (CLOACI-I-0100 / T-0601). Unlabeled — single \
         global counter is sufficient."
    );
    metrics::describe_histogram!(
        "cloacina_reactor_fire_duration_seconds",
        "Wall-clock duration of the user's compiled graph body (the time \
         inside `(graph)(snapshot).await`). Excludes cache lookup and \
         persistence overhead."
    );
    metrics::describe_gauge!(
        "cloacina_reactor_cache_age_seconds",
        "Age in seconds of the most-recent emission per source held in the \
         reactor's input cache. Refreshed on every boundary arrival (every \
         known source is re-emitted, so sources that fall silent show \
         increasing staleness). Sources that have never emitted are absent \
         from the gauge until their first boundary."
    );
    metrics::describe_gauge!(
        "cloacina_ws_connections_active",
        "Currently open WebSocket connections by endpoint. `endpoint` is \
         bounded `{accumulator, reactor}`. RAII-guarded so a panic inside a \
         handler still decrements on Drop — defends against the leak shape \
         that motivated T-0534."
    );
    metrics::describe_counter!(
        "cloacina_ws_messages_total",
        "Total WebSocket messages by `endpoint` (`accumulator` | `reactor`) \
         and `direction` (`in` | `out`). Counts framed messages — ping/pong \
         heartbeats handled by axum are excluded."
    );
    metrics::describe_counter!(
        "cloacina_ws_auth_failures_total",
        "Total rejected WebSocket upgrade requests by bounded `reason`: \
         `ticket_expired`, `invalid_key`, `tenant_mismatch`, \
         `not_authorized`."
    );
}

/// Describes the metrics of the delivery outbox, and the metrics of the
/// modules that describe their own.
fn describe_delivery_metrics() {
    // Delivery substrate (COLLIERY-I-0114 / CLOACINA-T-0628). Backstop sweeper signals.
    metrics::describe_counter!(
        "cloacina_delivery_outbox_sweep_runs_total",
        "Total delivery-outbox sweep ticks. Sustained zero (with non-zero \
         outbox depth) means the sweeper is wedged; sustained high cadence is \
         expected and cheap (one scan per `sweep_interval`)."
    );
    metrics::describe_counter!(
        "cloacina_delivery_outbox_sweep_redeliveries_total",
        "Rows the sweeper reset from `delivered` back to `pending` because \
         their ack didn't arrive within `stuck_threshold` — i.e. rows the \
         relay had to retry via the backstop, not the normal NOTIFY path. \
         Sustained non-zero means recipients are disconnecting before \
         acking, or NOTIFY is being missed; chase via outbox-depth and the \
         WS connection metric."
    );
    metrics::describe_gauge!(
        "cloacina_delivery_outbox_open",
        "Current count of non-`acked` rows in `delivery_outbox` (sum of \
         `pending` + `delivered`). Sustained growth means delivery is wedged \
         — the analog of the compiler `sweep_resets_total` signal."
    );
    // CLOACINA-T-1024: the alert webhook counters.
    crate::alerts::describe_metrics();
    crate::actuator::builds::describe_metrics();
    crate::actuator::kubernetes::describe_metrics();
    crate::fleet_poll_dispatcher::describe_metrics();
    crate::autoscaler::step::describe_metrics();
    crate::tenants_file::reconcile::describe_metrics();
}

/// Describes the metrics of the agent fleet: roster, reports and dispatch.
fn describe_fleet_metrics() {
    // Execution-agent fleet (COLLIERY-I-0113 / CLOACINA-T-0634).
    metrics::describe_counter!(
        "cloacina_fleet_agents_evicted_total",
        "Agents removed by the fleet heartbeat sweeper after their heartbeat \
         went stale (older than 3× the advertised interval). Sustained \
         non-zero means agents are dying or losing connectivity."
    );
    metrics::describe_counter!(
        "cloacina_fleet_orphan_results_total",
        "Agent reports that no dispatch on any replica waited for: the report \
         of an older dispatch of a task, a second report, or a report whose \
         replica stopped (CLOACINA-T-1013, CLOACINA-T-1015). Counted when the \
         stored report is deleted by age, about 15 minutes after it came. The \
         report changes no state. Each one is work that ran and was not used; \
         sustained non-zero means tasks time out or agents are declared dead \
         while they still run."
    );
    metrics::describe_counter!(
        "cloacina_fleet_results_stored_for_replica_total",
        "Agent reports that reached a replica with no wait for them, and that \
         this replica stored in the result inbox for the replica that \
         dispatched the task (CLOACINA-T-1015, CLOACINA-T-1165). `tenant` is \
         the tenant of the agent that sent the report. A report that no \
         replica takes is also counted here, and later in \
         `cloacina_fleet_orphan_results_total`. Non-zero only with more than \
         one server replica."
    );
    metrics::describe_counter!(
        "cloacina_fleet_cancels_sent_total",
        "Cancel messages the server sent to an agent for a dispatch whose \
         result wait ended with no report (CLOACINA-T-1028). The agent kills \
         the task's worker process. Each one is an attempt that an agent did \
         not report in the task's time limit plus 30 seconds."
    );
    metrics::describe_counter!(
        "cloacina_fleet_late_report_waits_total",
        "Result waits that went on past the task's time limit plus 30 \
         seconds because the agent still held the packet: a finished result \
         it could not deliver yet, for example while the database was away \
         (CLOACINA-T-1251). The wait goes on for up to 15 minutes."
    );
    metrics::describe_counter!(
        "cloacina_fleet_undecodable_packets_total",
        "Work packets that their agent could not decode and reported with \
         POST /v1/agent/undecodable, by kind (CLOACINA-T-1058). Any value \
         above zero means a server and an agent of different versions."
    );
    metrics::describe_counter!(
        "cloacina_fleet_refused_undecodable_total",
        "POST /v1/agent/undecodable calls that named a delivery row not \
         addressed to the calling agent in its tenant (CLOACINA-T-1058). \
         Nothing changes."
    );
    metrics::describe_counter!(
        "cloacina_priority_held_total",
        "Runs that started at a lower priority than the one asked for, \
         because the limit of the tenant or of who asked does not allow \
         that priority, by tenant (CLOACINA-T-1045, CLOACINA-T-1813)."
    );
    metrics::describe_counter!(
        "cloacina_reactor_predicate_errors_total",
        "Reactor subscription predicates that failed to evaluate, by \
         reactor. The subscription tries the firing again on the next tick."
    );
    metrics::describe_counter!(
        "cloacina_reactor_predicate_dead_letters_total",
        "Reactor firings given up after their subscription's predicate \
         failed 5 times in a row, by reactor. Each one started no workflow."
    );
    metrics::describe_counter!(
        "cloacina_scheduler_tasks_abandoned_total",
        "Tasks the stale-claim sweeper marked Failed with an ABANDONED: \
         error, because their claim went stale after the last recovery the \
         cap allows."
    );
    metrics::describe_counter!(
        "cloacina_python_import_interrupted_total",
        "Python package imports that hung and were interrupted: the load \
         failed and the interpreter stayed usable."
    );
    metrics::describe_gauge!(
        "cloacina_python_runtime_wedged",
        "1 when the embedded Python interpreter of the process is wedged (an \
         import that could not be interrupted holds it), else 0. While it is \
         1, restart the process."
    );
}

/// Describes the metrics of agent workers, refused reports, delivery and
/// dispatch waits.
fn describe_agent_metrics() {
    metrics::describe_counter!(
        "cloacina_fleet_worker_starts_total",
        "Jobs (tasks and polls) that agents ran in a worker process, \
         from the agents' heartbeats (CLOACINA-T-1126): `start` is `cold` (a \
         new worker process, which loads the package) or `warm` (a worker \
         that ran a job of the same package version and tenant before and \
         kept the package loaded). Inline jobs are not counted. A low share \
         of `warm` means jobs pay the package load."
    );
    metrics::describe_counter!(
        "cloacina_fleet_warm_workers_retired_total",
        "Warm worker processes that agents ended, from the agents' heartbeats \
         (CLOACINA-T-1126), by `reason`: `idle`, `max_jobs`, `memory` (it \
         held more memory after a job than its agent allows), `dirty` (a \
         job changed the environment or left a process running), \
         `pool_full`, `pressure` (the agent was short of memory), `dead`, \
         `other`. A worker killed with its job (time limit, memory limit, \
         cancel) is not counted here."
    );
    metrics::describe_counter!(
        "cloacina_fleet_refused_results_total",
        "Agent reports for a dispatch this replica waits for that were refused \
         because of their sender (CLOACINA-T-1050): `reason` is `other_tenant` \
         (the agent is in another tenant than the dispatch) or `not_the_target` \
         (the packet is not addressed to that agent). The report changes no \
         state. An honest agent does not cause one."
    );
    metrics::describe_counter!(
        "cloacina_fleet_dispatches_taken_over_total",
        "Fleet dispatches whose server replica stopped, taken up by another \
         replica (CLOACINA-T-1084). `outcome`: `waiting` (the packet is open; \
         this replica waits for the report), `stored_report` (the report was \
         stored while no replica waited; this replica applies it), `lost` (no \
         report comes; the stale claim sweeper sends the task again)."
    );
    metrics::describe_counter!(
        "cloacina_delivery_refused_acks_total",
        "Acks on the delivery WebSocket for an outbox row that is not addressed \
         to the connection's own recipient and tenant (CLOACINA-T-1052). The \
         row is left as it is. One per re-targeted packet that an evicted \
         agent acks is normal; more means a client acks rows it was not sent."
    );
    metrics::describe_counter!(
        "cloacina_delivery_refused_subscriptions_total",
        "Delivery WebSocket upgrades refused because the key may not open the \
         recipient (CLOACINA-T-1051): `reason` is `unknown_agent`, \
         `other_tenant`, `other_key`, `no_owner`, `no_tenant` or \
         `unknown_recipient`."
    );
    metrics::describe_counter!(
        "cloacina_fleet_dispatch_deferred_total",
        "Fleet dispatch tries put back in the queue because no agent could \
         take the task: no live agent of its tenant had a free slot, or the \
         chosen agent was full (CLOACINA-T-1012). The task keeps its attempt \
         count and is tried again after 2 s. Sustained growth means a tenant \
         needs more agents."
    );
    metrics::describe_counter!(
        "cloacina_fleet_artifact_fetch_refusals_total",
        "Fleet dispatches that an agent refused because it could not fetch \
         the task's package artifact or source (CLOACINA-T-1064). The task \
         waits and is dispatched again with no use of a retry attempt, for \
         up to --fleet-artifact-fetch-wait-s per attempt; the refusal at or \
         past that limit fails the attempt and is counted too. Sustained \
         growth means agents cannot reach the server's artifact route, or a \
         package artifact is gone."
    );
    metrics::describe_counter!(
        "cloacina_fleet_secret_key_waits_total",
        "Fleet dispatches of a task that binds a secret, put back in the \
         queue because the chosen agent had no one-time secret key left \
         (CLOACINA-T-1172). The task keeps its attempt, waits with the reason \
         secret_keys and is tried again after 2 s; the agent's next heartbeat \
         refills its pool. Sustained growth means an agent does not post new \
         keys."
    );
    metrics::describe_counter!(
        "cloacina_fleet_work_reassigned_total",
        "In-flight delivery_outbox rows re-targeted from an evicted (dead) \
         agent to a live agent by the heartbeat sweeper's reclaim path \
         (CLOACI-T-0634). Tracks how much work crashed agents shed onto the \
         rest of the fleet."
    );
    metrics::describe_gauge!(
        "cloacina_fleet_agent_sockets_unregistered",
        "Agent delivery sockets that this replica's last heartbeat-sweeper \
         tick found with no roster row, and closed (CLOACINA-T-1190). Such an \
         agent gets no work until it registers again; with its socket closed \
         it does. Non-zero after a database outage means the sweep evicted \
         agents that were alive."
    );
    metrics::describe_counter!(
        "cloacina_fleet_agent_sockets_closed_total",
        "Agent delivery sockets that this replica's heartbeat sweeper closed \
         because the agent had no roster row (CLOACINA-T-1245). The counter \
         of cloacina_fleet_agent_sockets_unregistered: a scrape between two \
         ticks still sees each close. Growth after a database outage means \
         the sweep evicted agents that were alive."
    );
}

/// Describes the metrics of failed persists, value limits and context sizes.
fn describe_persist_and_context_metrics() {
    metrics::describe_counter!(
        "cloacina_reactor_persist_failures_total",
        "Total `persist_reactor_state` failures, broken down by branch. \
         `kind` ∈ `cache_serialize`, `dirty_serialize`, `seq_serialize`, \
         `save`. The reactor downgrades to `ReactorHealth::Degraded` after \
         5 consecutive failures (any kind) and recovers on the next success. \
         See CLOACI-I-0108 / T-0590."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_persist_failures_total",
        "Total accumulator persist failures, broken down by call site. \
         `kind` ∈ `checkpoint` (polling-accumulator save), `boundary` \
         (persist_boundary), `batch_buffer` (batch accumulator buffer save). \
         Replaces the silent `let _ = persist_*` patterns flagged as OPS-15."
    );
    metrics::describe_counter!(
        "cloacina_accumulator_values_over_limit_total",
        "Values over the value limit of a reactor in the graph runner \
         (CLOACINA-T-1327), by `accumulator` and `at`: `socket` (an injected \
         event, dropped), `source` (an event of a stream source, dropped) or \
         `emit` (a value the accumulator gave, not sent to the reactor)."
    );
    metrics::describe_counter!(
        "cloacina_reactor_checkpoint_size_warnings_total",
        "Checkpoints of a reactor in the graph runner over the warning size \
         (CLOACINA-T-1327). They are sent and stored."
    );
    metrics::describe_counter!(
        "cloacina_reactor_checkpoints_over_max_total",
        "Checkpoints of a reactor in the graph runner over the maximum size \
         (CLOACINA-T-1327). They are not sent: the reactor runs on, shows as \
         degraded, and nothing after its last stored checkpoint is durable."
    );
    metrics::describe_counter!(
        "cloacina_reactor_metrics_left_out_total",
        "What the worker of a reactor on an agent, or its agent, did not keep \
         of the reactor's metrics for the server (CLOACINA-T-1367). `kind` ∈ \
         `observation` (a histogram observation over the most of one frame), \
         `series` (a record to a series over the most of one frame). Above \
         zero: the histograms of the reactor have fewer observations than \
         the worker made, or some of its series are short."
    );
    metrics::describe_counter!(
        "cloacina_reactor_metrics_refused_total",
        "Reactor metrics from an agent that the server did not record \
         (CLOACINA-T-1367). `reason` ∈ `not_owner` (a frame of an agent that \
         is not the owner of the reactor at that epoch; one after a reactor \
         moved is normal), `owner_not_read` (the database did not answer), \
         `invalid` (a frame that does not parse), `too_large` (a frame with \
         too many series or observations), `unknown_series` (one series that \
         the graph code does not record). An honest agent of this release \
         causes only `not_owner` and `owner_not_read`."
    );
    metrics::describe_counter!(
        "cloacina_context_size_warnings_total",
        "Total task contexts over the warning size (`--context-warn-bytes`, \
         default 1 MiB) and not over the hard limit, by tenant \
         (CLOACINA-T-1047). Counted for the context a task returns and for \
         the input context built for a task. Each one also writes a warn log \
         with the task, the size and the largest keys."
    );
    metrics::describe_histogram!(
        "cloacina_context_size_bytes",
        "Serialized size in bytes of a task context, by kind and tenant \
         (CLOACINA-T-1047). kind is `result` (the context a task returned, \
         measured where the result is written, for the in-process and the \
         fleet executor) or `input` (the context built for a task from its \
         dependencies, measured before the task runs or is sent to an \
         agent). A context over the hard limit is recorded too."
    );
    metrics::describe_counter!(
        "cloacina_context_merge_failures_total",
        "Total failures merging dependency contexts into a task's input \
         context. `kind` ∈ `parse` (dependency context JSON failed to \
         deserialize — fails the task as `ContextLoadFailed`), `merge` \
         (Context API rejected an insert/update — counted but does not \
         fail the task). Closes COR-11."
    );
}
