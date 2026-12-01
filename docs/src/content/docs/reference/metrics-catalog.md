---
title: "Metrics Catalog"
description: "Complete reference for every cloacina_* and cloacina_compiler_* Prometheus metric: name, type, labels, meaning, and example PromQL."
sidebar:
  order: 15
---

The server (`cloacina-server`) and the compiler (`cloacina-compiler`) give
their metrics at `GET /metrics`, in the Prometheus text format. The two
endpoints need no API key, so Prometheus can read them with no credentials.

By default, `/metrics` is on the main listener of each binary. If you set
`--metrics-bind`, the binary serves `/metrics` only on that address. The main
listener then answers 404 for `/metrics`.

`cloacinactl daemon` has no `/metrics` endpoint. Read its logs.

The CI job `metrics-format` runs `angreal test metrics-format`. This task
starts the server and the compiler and sends each `/metrics` output to
`promtool check metrics`. If the job fails, a metric change broke the format.

## Metric reference

Each metric name starts with `cloacina_`. Each label has a limited set of
values. No metric uses a task ID or a package name as a label. A new metric
must keep this rule: see [Add a metric](#add-a-metric).

Two labels come from names that a tenant or an operator chooses:

- `tenant` is the tenant schema of the runner that records the metric. The
  value is `public` for the default schema and for an embedded runner. There
  is one value for each tenant.
- `workflow` is the workflow name. A tenant chooses it in its package, so the
  server limits it. The first 100 names of a tenant in a server process keep
  their name. The server counts each later name as `workflow="other"`. The
  set starts empty after a restart. The value is `unknown` when a task name
  has no workflow part.

A counter has at most this number of series: tenants × 101 workflows × the
`status` and `reason` values. If that is too many for your Prometheus, drop
the `workflow` label with a `metric_relabel_configs` `labeldrop` rule.

Each metric with the `tenant` label grows with the number of tenants. No
setting limits it.

The server writes each histogram as a Prometheus summary, not with buckets.
Each label set is 9 series: 7 `quantile` values, `_sum` and `_count`. There
is no `_bucket` series. For example, `cloacina_context_size_bytes` (`kind`,
`tenant`) is 18 series for each tenant that has run a task. 1,000 tenants give
18,000 series. A gauge with only the `tenant` label is one series for each
tenant.

The server test `test_i0099_cardinality_within_ceiling` counts the label sets
of one tenant. It does not count the `tenant` label or the `quantile` label.
The test fails a metric that has more than 64 label sets. The limit for the
two API request metrics is 256. This limit is in the test only. A running
server has no such limit.

### Counters

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_workflows_total` | `status`, `reason`, `workflow`, `tenant` | Total workflow executions. `status` ∈ `completed`, `failed`. `reason` is `ok` on success, `dependency_failed` on failure (workflow failure is always downstream of task failure). `workflow` is the workflow name (capped, see above); `tenant` is the tenant schema. |
| `cloacina_tasks_total` | `status`, `reason`, `workflow`, `tenant` | Total task attempts, counted where the result is written, so a task run in-process and a task run by a fleet agent are counted the same way. `status` ∈ `completed`, `failed`, `retried` (the attempt failed and a retry is scheduled). `reason` is `ok` on success, or one of: `task_error`, `timeout`, `validation_failed`, `infrastructure`, `context_load_failed`, `context_too_large` (a context over the hard size limit), `task_not_found`, `claim_lost`, `unknown`. `workflow` and `tenant` as above. A dispatch that is put off for capacity is not an attempt and is not counted. |
| `cloacina_api_requests_total` | `method`, `status` | Total HTTP API requests. `method` is the HTTP verb; `status` is the numeric HTTP status code. |
| `cloacina_scheduler_claim_attempts_total` | `outcome` | Task claim attempts. `outcome` ∈ `claimed` (the runner claimed the task), `contended` (another runner holds the claim), `error` (the claim query failed; the task stays Ready for the next tick), `empty` (a scheduler tick found no ready tasks). |
| `cloacina_scheduler_heartbeat_writes_total` | — | Total successful heartbeat writes by the per-task heartbeat loop. Failed heartbeats are recorded only in logs. |
| `cloacina_scheduler_stale_claims_swept_total` | — | Total stale claims released by the stale-claim sweeper. Each increment corresponds to one task whose runner heartbeat had expired and was reset to Ready. |
| `cloacina_supervisor_restarts_total` | `graph`, `component`, `reason` | Total computation-graph supervisor restarts. `component` ∈ `reactor` or an accumulator name. `reason` is `panic` (JoinError::is_panic), `error` (any other terminated handle), or `shutdown_timeout` (graceful-shutdown path). |
| `cloacina_accumulator_events_total` | `graph`, `accumulator`, `kind` | Total events processed by computation-graph accumulators. `kind` ∈ `passthrough`, `stream`, `polling`, `batch`. `graph` is the deployed graph name (or `embedded` for runtimes without a DAL). |
| `cloacina_accumulator_checkpoint_writes_total` | `graph`, `accumulator` | Total successful checkpoint writes via `CheckpointHandle::save` or `persist_boundary`. Failed writes appear only in logs. |
| `cloacina_accumulator_events_dropped_total` | `accumulator`, `kind` | Events that an accumulator made by `#[passthrough_accumulator]`, `#[stream_accumulator]` or `#[batch_accumulator]` dropped because they do not deserialize to its event type. `kind` ∈ `passthrough`, `stream`, `batch`. Each drop also writes a warn log with the accumulator name and the error. CLOACINA-T-1210. |
| `cloacina_reactor_fires_total` | `graph`, `reactor`, `strategy` | Total reactor fires (graph executions). `strategy` ∈ `when_any`, `when_all`, `sequential` — projects the (criteria × input_strategy) axes onto a single bounded label. |
| `cloacina_ws_messages_total` | `endpoint`, `direction` | WebSocket framed messages by `endpoint` (`accumulator` \| `reactor`) and `direction` (`in` \| `out`). Ping/pong handled by axum are excluded. |
| `cloacina_ws_auth_failures_total` | `reason` | Rejected WebSocket upgrade requests. `reason` ∈ `ticket_expired`, `invalid_key` (the bearer API key is not valid), `tenant_mismatch`, `not_authorized`. |
| `cloacina_reactor_persist_failures_total` | `graph`, `reactor`, `kind` | Reactor state-persistence failures. `kind` ∈ `cache_serialize`, `dirty_serialize`, `seq_serialize`, `save`. The reactor downgrades to `Degraded` after 5 consecutive failures and recovers on the next success. |
| `cloacina_accumulator_persist_failures_total` | `graph`, `accumulator`, `kind` | Accumulator persist failures. `kind` ∈ `checkpoint` (polling save), `boundary` (persist_boundary), `batch_buffer` (batch buffer save). |
| `cloacina_context_merge_failures_total` | `kind` | Failures merging dependency contexts. `kind` ∈ `parse` (JSON deserialize failed — fails the task as `ContextLoadFailed`), `merge` (Context API rejected an insert/update; counted but does not fail the task). Closes COR-11. |
| `cloacina_context_size_warnings_total` | `tenant` | Task contexts over the warning size (`--context-warn-bytes`, default 1 MiB) and not over the hard limit. Counted for the context a task returns and for the input context built for a task. Each one also writes a warn log with the task, the size and the largest keys. Growth means a workflow passes data in its context that belongs in storage. See [Context size limits](../../explanation/engine/context-management/#context-size-limits). CLOACINA-T-1047. |
| `cloacina_audit_write_errors_total` | — | Audit rows that could not be written to `audit_events`. The action itself still ran; its audit row is missing. Alert on any increase. See [Read the Audit Record](../../how-to/service/security/audit-record/). |
| `cloacina_fleet_agents_evicted_total` | — | Fleet: agents removed by the heartbeat sweeper after their heartbeat went stale (older than `--agent-liveness-misses` × the advertised interval). Sustained non-zero means agents are dying or losing connectivity. CLOACI-I-0114 / T-0634. |
| `cloacina_fleet_agent_sockets_unregistered` | — | Fleet, gauge, per replica: agent delivery sockets that the last tick of the replica's heartbeat sweeper found with no roster row, and closed. Such an agent gets no work until it registers again. When its socket closes, it registers again. A value above zero after a database outage means that the sweep removed agents that were alive. Each closed socket also writes a warn log with the agent ID. CLOACINA-T-1190. |
| `cloacina_fleet_agent_sockets_closed_total` | — | Fleet, per replica: agent delivery sockets that the replica's heartbeat sweeper closed because the agent had no roster row. The counter of `cloacina_fleet_agent_sockets_unregistered`: a scrape between two ticks still sees each close, for example with `increase(cloacina_fleet_agent_sockets_closed_total[10m]) > 0`. Growth after a database outage means that the sweep removed agents that were alive. CLOACINA-T-1245. |
| `cloacina_fleet_work_reassigned_total` | — | Fleet: in-flight `delivery_outbox` rows re-targeted from an evicted (dead) agent to a live agent by the sweeper's reclaim path. Tracks how much work crashed agents shed onto the rest of the fleet. CLOACI-T-0634. |
| `cloacina_fleet_dispatches_taken_over_total` | `outcome` | Fleet: dispatches whose server replica stopped (claim heartbeat older than 60 s), taken up by another replica. `outcome` ∈ `waiting` (the packet is open; this replica waits for the report), `stored_report` (the report was stored while no replica waited; this replica applies it), `lost` (no report comes; the stale-claim sweep sends the task again). Rises at each server restart or rolling upgrade with fleet tasks in flight. A series appears after its first takeover. CLOACINA-T-1084. |
| `cloacina_fleet_orphan_results_total` | — | Fleet: agent reports that no dispatch on any replica waited for (the report of an older dispatch of a task, a second report, or a report for a dispatch that no replica took over). Counted when the stored report is deleted by age, about 15 minutes after it came. The report changes no state. Each one is work that ran and was not used. CLOACINA-T-1013, CLOACINA-T-1015. |
| `cloacina_fleet_results_stored_for_replica_total` | `tenant` | Fleet: agent reports that came to a server replica that did not wait for them. The replica stores each one in the result inbox for the replica that dispatched the task. `tenant` is the tenant of the agent that sent the report. The replica that stores the report counts it. If no replica takes the report, `cloacina_fleet_orphan_results_total` also counts it. The value is above zero only with more than one server replica: add the values of all replicas. A series appears after its first count. CLOACINA-T-1015, CLOACINA-T-1165. |
| `cloacina_fleet_cancels_sent_total` | — | Fleet: cancel messages the server sent to an agent for a dispatch whose result wait ended with no report. The agent kills the task's worker process. Each one is an attempt that an agent did not report in the task's time limit plus 30 seconds. CLOACINA-T-1028. |
| `cloacina_fleet_late_report_waits_total` | — | Fleet: result waits that went on past the task's time limit plus 30 seconds because the agent still held the packet (a finished result it could not deliver yet, for example while the database was away). The wait goes on for up to 15 minutes. CLOACINA-T-1251. |
| `cloacina_fleet_graph_late_report_waits_total` | — | Fleet: graph firing result waits that went on past the firing's time limit plus 30 seconds because the agent still held the packet (a finished firing it could not report yet, for example while the database was away). The wait goes on for up to 15 minutes, and the reactor waits for its firing meanwhile. CLOACINA-T-1258. |
| `cloacina_fleet_worker_starts_total` | `start` | Fleet: jobs (tasks and graph firings) that agents ran in a worker process, from the agents' heartbeats. `start` ∈ `cold` (a new worker process, which loads the package), `warm` (a [warm worker](../../explanation/service/execution-agent-fleet/#warm-workers) that kept the package loaded). Inline jobs are not counted. A low share of `warm` means jobs pay the package load. A series appears after its first count. CLOACINA-T-1126. |
| `cloacina_fleet_warm_workers_retired_total` | `reason` | Fleet: warm workers that agents ended, from the agents' heartbeats. `reason` ∈ `idle`, `max_jobs`, `memory` (it held more memory after a job than its agent allows), `dirty` (a job changed the environment or left a process running), `pool_full`, `pressure` (the agent was above 80% of its memory), `dead`, `other`. A worker killed with its job (memory limit, time limit, cancel) is not counted. A series appears after its first count. CLOACINA-T-1126. |
| `cloacina_fleet_refused_results_total` | `reason` | Fleet: agent reports for a dispatch this replica waits for that were refused because of their sender. `reason` ∈ `other_tenant` (the agent is in another tenant than the dispatch), `not_the_target` (the work packet is not addressed to that agent). The report changes no state and is not stored. An honest agent does not cause one. A series appears after its first refusal. CLOACINA-T-1050. |
| `cloacina_trigger_polls_total` | `outcome` | Polls of poll triggers by the scheduler. `outcome` ∈ `fire`, `skip`, `error` (no answer, or the trigger's error; the reason is in the trigger's `last_poll_error`), `in_flight` (an interval skipped because the last poll of the trigger still runs). CLOACINA-T-1077. |
| `cloacina_fleet_polls_total` | `answer` | Fleet: polls of poll triggers and of Python polling accumulators sent to agents. `answer` ∈ `fire`, `skip` (a trigger), `emit`, `skip` (an accumulator: a value, or no change), `failed` (the code returned an error on the agent), `missed` (no answer: see `cloacina_fleet_polls_missed_total`). Each poll is one dispatch. CLOACINA-T-1077, CLOACINA-T-1156. |
| `cloacina_fleet_polls_missed_total` | `reason` | Fleet: polls that got no answer, so nothing fired or was emitted. `reason` ∈ `no_build` (no active build of the package), `no_agent` (no live agent of the tenant that runs such polls has a free slot), `enqueue`, `no_answer` (no answer within `--fleet-poll-timeout-s` plus 10 s), `refused` (the agent did not run it), `bad_answer`. Sustained `no_agent` means the tenant has no agent of this release running. CLOACINA-T-1077, CLOACINA-T-1156. |
| `cloacina_accumulator_polls_total` | `outcome` | Polls of Python polling accumulators sent to agents, as the accumulator in the server sees them. `outcome` ∈ `emit`, `skip` (no change), `missed` (no answer; the reason is logged), `in_flight` (an interval skipped because the last poll still ran). CLOACINA-T-1156. |
| `cloacina_fleet_pool_scaled_total` | `direction` | Fleet: changes of a pool's agent count by the autoscaler. `direction` ∈ `up` (waiting work that does not fit), `down` (back to the pool's min after it was idle for `CLOACINA_AUTOSCALE_IDLE_S`). Counted only by the replica that led the tick. A series appears after its first change. CLOACINA-T-1029. |
| `cloacina_fleet_undecodable_packets_total` | `kind` | Fleet: work packets that their agent could not decode and reported with `POST /v1/agent/undecodable`. `kind` ∈ `agent_work` (a task), `agent_graph` (a graph firing), `agent_poll` (a poll of a poll trigger). The dispatch fails at once with an error that names the two versions. Any value above zero means a server and an agent of different versions: run the same version on both. A series appears after its first packet. CLOACINA-T-1058. |
| `cloacina_fleet_refused_undecodable_total` | — | Fleet: `POST /v1/agent/undecodable` calls that named a delivery row not addressed to the calling agent in its tenant. Nothing changes. An honest agent does not cause one. CLOACINA-T-1058. |
| `cloacina_priority_held_total` | `tenant` | Runs that started at a lower [priority](../../explanation/priority/) than the one asked for, because who asked may not set that priority: a run request above the limit of its key, or a package that declares more than a package may. One for each such run. CLOACINA-T-1045. |
| `cloacina_fleet_dispatch_deferred_total` | — | Fleet: dispatch tries put back in the queue because no agent could take the task (no live agent of its tenant had a free slot, or the chosen agent was full). The task keeps its attempt count and is tried again after 2 s. Sustained growth means a tenant needs more agents. CLOACINA-T-1012. |
| `cloacina_fleet_artifact_fetch_refusals_total` | — | Fleet: dispatches that an agent refused because it could not fetch the task's package artifact or source. The task waits and is dispatched again, with no use of a retry attempt, for up to `--fleet-artifact-fetch-wait-s` per attempt; the refusal at or past that limit fails the attempt and is counted too. A short burst is a server restart or an artifact still on its way; sustained growth means agents cannot reach the server's artifact route, or a package artifact is gone. CLOACINA-T-1064. |
| `cloacina_fleet_secret_key_waits_total` | — | Fleet: dispatches of a task that binds a secret, put back in the queue because the chosen agent had no one-time secret key left. The task keeps its attempt count, waits with the reason `secret_keys`, and the server tries it again after 2 s. The next heartbeat of the agent fills its pool again. A short burst after many secret tasks at once is normal. Sustained growth means that an agent does not post new keys: look for `key replenish` warnings in the agent's log. CLOACINA-T-1172. |
| `cloacina_tenant_compiler_starts_total` | — | Per-tenant compilers started by the fleet loop: one for each time a tenant's build queue got work while its compiler was not running. Each start is a cold start: the compiler's cargo caches are empty. A high rate against the build rate means the cooldown (`CLOACINA_TENANT_COMPILER_COOLDOWN_S`) is shorter than the gap between a tenant's publishes. CLOACINA-T-1034. |
| `cloacina_delivery_outbox_sweep_runs_total` | — | Delivery-outbox sweeper: total sweep passes executed. Complements the `cloacina_delivery_outbox_open` gauge. |
| `cloacina_delivery_outbox_sweep_redeliveries_total` | — | Delivery-outbox sweeper: total outbox rows re-delivered by a sweep pass (e.g. after a missed acknowledgement). |
| `cloacina_delivery_refused_acks_total` | — | Delivery WebSocket: acks that named an outbox row not addressed to the connection's own recipient and tenant. The row is left as it is. An evicted agent that acks a packet re-targeted to another agent counts one; more means a client acks rows it was not sent. CLOACINA-T-1052. |
| `cloacina_delivery_refused_subscriptions_total` | `reason` | Delivery WebSocket: upgrades refused because the key may not open the recipient. `reason` ∈ `unknown_agent`, `other_tenant`, `other_key`, `no_owner`, `no_tenant`, `unknown_recipient`. A series appears after its first refusal. CLOACINA-T-1051. |
| `cloacina_alert_webhook_sent_total` | `event` | Alert webhook: requests the receiver answered with a 2xx status. `event` ∈ `failed`, `completed`, `cancelled`. Zero while no `--alert-webhook-url` is set. See [Alert on a Failed Run](../../how-to/service/alert-on-a-failed-run/). CLOACINA-T-1024. |
| `cloacina_alert_webhook_failed_total` | `reason` | Alert webhook: sends that failed and will be tried again. `reason` ∈ `timeout`, `status` (a status outside 2xx), `transport` (no connection, TLS, DNS), `load` (the run could not be read). Sustained growth means the receiver is down or slow. |
| `cloacina_alert_webhook_dropped_total` | `reason` | Alert webhook: alerts given up without a 2xx answer. `reason` ∈ `attempts` (`--alert-webhook-max-attempts` sends failed), `expired` (not sent 24 hours after the run ended), `invalid` (the stored notice could not be read). Each one is an alert that nobody got. |
| `cloacina_reactor_firings_total` | `graph`, `reactor` | `reactor_firings` rows written by a reactor, one for each fire. The subscription poller reads these rows. Counts successful writes only; a failed write is in the logs. |
| `cloacina_reactor_firings_pruned_total` | — | Reactor firing-history rows pruned during retention cleanup. Each increment counts one pruned firing record. |
| `cloacina_reactor_predicate_errors_total` | `reactor` | Reactor subscription predicates that failed to evaluate. The firing is not dropped: the subscription holds its watermark and tries the firing again on the next tick. |
| `cloacina_reactor_predicate_dead_letters_total` | `reactor` | Reactor firings given up after their subscription's predicate failed 5 times in a row. The subscription is marked degraded and moves past the firing. Each one is a firing that started no workflow. |
| `cloacina_scheduler_tasks_abandoned_total` | — | Tasks the stale-claim sweeper marked `Failed` with an `ABANDONED:` error, because their claim went stale after the last recovery the cap allows. Each one also writes a `TaskAbandoned` event. |
| `cloacina_auth_login_attempts_total` | `outcome` | Local-login attempts. `outcome` ∈ `ok` (password verified, key minted), `denied` (unknown user, wrong password or disabled account; the three are not told apart), `throttled` (refused before the password check, because a throttle key was locked). A sustained `denied` rate is a credential-stuffing signal. |
| `cloacina_auth_login_lockouts_total` | `scope` | Local-login lockouts, counted once when the lock starts, not once per refused attempt. `scope` ∈ `username`, `ip`. Pairs with the `auth.login.lockout` audit event. |
| `cloacina_python_import_interrupted_total` | — | Python package imports that hung and were interrupted: the load failed and the interpreter stayed usable. |
| `cloacina_retention_rows_deleted_total` | `table` | Rows removed by the server's background retention job, summed over the admin schema and all tenant schemas. `table` ∈ `workflow_executions`, `task_executions`, `task_execution_metadata`, `contexts`, `execution_events`, `recovery_events`, `schedule_executions`, `delivery_outbox`, `workflow_execution_package_pins` (CLOACINA-T-1130), `task_attempt_errors` (CLOACINA-T-1100), `task_attempt_outputs` (CLOACINA-T-1091; with a run, and by its own period). Only the replica that holds the retention lock for a tick counts. A series appears after its first removed row. CLOACINA-T-1023. |
| `cloacina_retention_errors_total` | — | Retention passes over one schema that failed (also: the tenant schema list could not be read). The pass is retried on the next tick. Sustained growth means run history is not being removed. CLOACINA-T-1023. |

### Histograms

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_api_request_duration_seconds` | `method`, `status` | Handler duration for HTTP API requests, measured inside the `api_request_metrics` middleware. |
| `cloacina_workflow_duration_seconds` | — | Wall-clock duration from workflow execution start to finalize (success or failure). |
| `cloacina_task_duration_seconds` | — | Wall-clock duration of a task attempt, from the start of its dispatch to the result, including timeouts. Recorded where the result is written, for the in-process and the fleet executor. For a fleet task it includes the hand-off to the agent and the wait for its report; a dispatch that fails before it reaches an agent is recorded with its short duration. |
| `cloacina_context_size_bytes` | `kind`, `tenant` | Serialized size in bytes of a task context. `kind` ∈ `result` (the context a task returned, measured where the result is written, for the in-process and the fleet executor), `input` (the context built for a task from its dependencies, measured before the task runs or is sent to an agent). A context over the hard limit is recorded too. The size of each saved result is also on the task (`context_size_bytes` in `GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`). CLOACINA-T-1047. |
| `cloacina_accumulator_emit_duration_seconds` | `graph`, `accumulator` | End-to-end emit latency per accumulator event: time from the event arriving on the merge channel through `process()`, boundary send, and checkpoint persistence. |
| `cloacina_reactor_fire_duration_seconds` | `graph`, `reactor` | Wall-clock duration of the user's compiled graph body (time inside `(graph)(snapshot).await`). Excludes cache lookup + persistence. |

### Gauges

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_active_workflows` | `tenant` | Workflow executions in `Pending` or `Running` state, per tenant. SQL-derived — re-seeded every scheduler tick from `workflow_executions` row count, so the value is correct by construction across crashes, claim loss, and finalize-path errors. Lags real DB state by at most one scheduler `poll_interval`. A server runs one scheduler per tenant, so each tenant has its own series; sum them for the server total. |
| `cloacina_active_tasks` | `tenant` | Task executions in the `Running` state, per tenant. SQL-derived — re-seeded every scheduler tick from a `task_executions WHERE status = 'Running'` count, so the value is correct by construction across crashes, claim loss, and panic-between-inc-and-dec paths. Lags real DB state by at most one scheduler `poll_interval`. One series per tenant; sum them for the server total. |
| `cloacina_scheduler_runs_failing_readiness` | `tenant` | Active workflow executions whose task readiness update failed on the last scheduler pass, per tenant. Such a run does not move on; the other runs of the pass do. The log has one `ERROR` line when a run's error starts or changes, then at most one line a minute with the count of failed passes since, and one `INFO` line when the update works again. Set on every pass. CLOACINA-T-1253. |
| `cloacina_waiting_tasks` | `tenant`, `pool`, `priority` | Tasks that wait for capacity, per tenant, [agent pool](../../explanation/service/execution-agent-fleet/#agent-pools) and workflow [priority](../../explanation/priority/): status `Ready` and past their `waiting_since`. `pool` is the pool the task names; a task with no pool is in `default`. `priority` is the workflow priority stored on the task, `0` to `10` (at most 11 values per pool; ageing does not change it). A tenant with no pools and no priorities has the one series `pool="default", priority="5"`. A series goes back to `0` when its last waiting task leaves. Sum over `priority` for the figure of a pool. `waiting_since` is a column of `task_executions`: it is set when the task becomes `Ready` and cleared when the task starts or ends. SQL-derived, read every 5 seconds. In fleet mode a task that found no free agent is put off for 2 s at a time; it is counted the whole time, also while the server holds it for a dispatch try. In process, a task that waits for a free executor slot is counted. A task in a retry backoff is not counted until the retry is due: its `waiting_since` is the retry's due time. `cloacina_fleet_dispatch_deferred_total` counts the dispatch tries that were put off. A fleet task that waits because agents cannot fetch its package artifact is counted here too. |
| `cloacina_oldest_waiting_task_age_seconds` | `tenant`, `pool`, `priority` | Seconds since the oldest waiting task of the pool at that workflow priority began to wait: now minus the earliest `waiting_since` (the time the task became `Ready`, or the due time of a retry); `0` when no task waits. A deferral for capacity does not restart it. Read with `cloacina_waiting_tasks`. Grows when tasks are ready and nothing runs them. |
| `cloacina_schedule_lag_seconds` | `tenant` | Seconds since the oldest `next_run_at` of the enabled, not paused cron schedules; `0` when no schedule is due. Set every second by the cron scheduler from the next-due time it holds, which it reads again after each cron check and at least once per cron poll interval. A due schedule that is not picked up keeps its `next_run_at`, so the value grows until it runs. An enabled schedule past its `end_date` also keeps a past `next_run_at` and shows as lag: disable it. |
| `cloacina_component_health` | `graph`, `component`, `state` | One-of indicator for a computation-graph component's current health. For each `(graph, component)` tuple the gauge is `1` on the current state and `0` on every other state. `state` is bounded: `healthy`, `degraded`, `starting`, `stopped`, `crashed`. Re-emitted every supervisor tick. |
| `cloacina_accumulator_buffer_depth` | `graph`, `accumulator` | Current internal buffer size for buffered accumulators. Meaningful for `batch` and stateful `stream` kinds; `passthrough` and `polling` emit `0` from runtime startup so dashboards see a stable series per (graph, accumulator). |
| `cloacina_reactor_cache_age_seconds` | `graph`, `reactor`, `source` | Age in seconds of the most-recent emission per source held in the reactor's input cache. Refreshed on every boundary arrival (all known sources re-emitted, so silent sources show increasing staleness). |
| `cloacina_ws_connections_active` | `endpoint` | Currently open WebSocket connections. `endpoint` ∈ `accumulator`, `reactor`. RAII-guarded so panics inside the handler still decrement on Drop. |
| `cloacina_fleet_pool_agents_desired` | `tenant`, `pool` | Fleet: the agent count the autoscaler wants for the pool, as set on the last tick of the fleet loop ([How a pool scales](../../explanation/service/execution-agent-fleet/#how-a-pool-scales)). Set only by the replica that led the tick, and only with the autoscaler on. CLOACINA-T-1029. |
| `cloacina_fleet_pool_agents_ready` | `tenant`, `pool` | Live agents of the pool (registered and heartbeating) on the last tick. Below `cloacina_fleet_pool_agents_desired` while agents start. CLOACINA-T-1029. |
| `cloacina_fleet_pool_cpu_requested_millis` | `tenant`, `pool` | CPU, in millicores, of the pool's tasks in flight and waiting, each as it counts on an agent of the pool (its request, or one slot's share). `0` for a pool whose agents report no CPU total. CLOACINA-T-1029. |
| `cloacina_fleet_pool_cpu_offered_millis` | `tenant`, `pool` | CPU, in millicores, that the pool's live agents report. CLOACINA-T-1029. |
| `cloacina_fleet_pool_memory_requested_bytes` | `tenant`, `pool` | Memory, in bytes, of the pool's tasks in flight and waiting, counted as for CPU. CLOACINA-T-1029. |
| `cloacina_fleet_pool_memory_offered_bytes` | `tenant`, `pool` | Memory, in bytes, that the pool's live agents offer to tasks (their memory less their own share). CLOACINA-T-1029. |
| `cloacina_fleet_pool_waiting_tasks` | `tenant`, `pool` | The pool's tasks that are Ready and on no agent, as the autoscaler read them on the last tick. Read the age with `cloacina_oldest_waiting_task_age_seconds`. CLOACINA-T-1029. |
| `cloacina_fleet_pool_waiting_unplaceable_tasks` | `tenant`, `pool` | Waiting tasks that request more than one agent of their pool holds: more agents cannot place them, and they do not scale the pool. Above `0` means the pool was made smaller after the package was published; raise the pool's limits or lower the request. CLOACINA-T-1029. |
| `cloacina_fleet_poll_floor_tenants` | — | Fleet: tenants that the fleet loop keeps at one agent or more, because they have a poll trigger or a loaded Python polling accumulator. The value is from the last tick of the fleet loop. Only the replica that led the tick sets it. CLOACINA-T-1077, CLOACINA-T-1164. |
| `cloacina_tenant_compiler_tenants_pending` | — | Tenants whose build queue has a `pending` or `building` package, read on each tick of the fleet loop. The `public` schema is not counted. Set only by the replica that led the tick, and only when the server runs a compiler per tenant. A value that stays above 0 while `cloacina_tenant_compiler_starts_total` does not move means compilers do not start or do not finish. CLOACINA-T-1034. |
| `cloacina_python_runtime_wedged` | — | `1` when the embedded Python interpreter of the process is wedged (an import that could not be interrupted holds it), else `0`. Set to `0` when a Python runtime starts. While it is `1`, Python package loads in the process hang or fail and `/ready` answers 503: restart the process. |
| `cloacina_delivery_outbox_open` | — | Current count of non-`acked` rows in `delivery_outbox` (`pending` + `delivered`) — the durable push queue that carries fleet work packets to agents. Sustained growth means delivery is wedged (no live agent for the recipient, or the relay isn't draining). CLOACI-I-0115. |

## Example PromQL queries

### Task throughput (per second, last 5m)

```promql
sum(rate(cloacina_tasks_total[5m]))
```

### Workflow failure rate, by reason

```promql
sum by (reason) (
  rate(cloacina_workflows_total{status="failed"}[5m])
)
```

### Task p95 duration

The server writes histograms as summaries, so read the `quantile` label.
Each server process gives its own quantile. Use `max` to see the worst process.

```promql
max(cloacina_task_duration_seconds{quantile="0.95"})
```

### API request p95 duration by method

```promql
max by (method) (cloacina_api_request_duration_seconds{quantile="0.95"})
```

### Work in flight now

```promql
sum(cloacina_active_workflows)
sum(cloacina_active_tasks)
```

Per tenant:

```promql
sum by (tenant) (cloacina_active_workflows)
sum by (tenant) (cloacina_active_tasks)
```

### Failed runs, by workflow and tenant

```promql
sum by (tenant, workflow) (
  increase(cloacina_workflows_total{status="failed"}[15m])
) > 0
```

### Backlog: tasks wait and nothing takes them

Alert when a task has waited for capacity for more than 5 minutes.

```promql
cloacina_oldest_waiting_task_age_seconds > 300
```

```promql
sum by (tenant) (cloacina_waiting_tasks)
```

The waiting tasks of one pool, which is what to size the pool by:

```promql
sum by (tenant) (cloacina_waiting_tasks{pool="large"})
```

The waiting tasks of each workflow priority, to see whether low priority
work (a history load) holds the queue:

```promql
sum by (tenant, priority) (cloacina_waiting_tasks)
```

### Schedules run late

Alert when a cron schedule is more than 2 minutes past its due time.

```promql
cloacina_schedule_lag_seconds > 120
```

### Task failures by reason

```promql
sum by (reason) (
  increase(cloacina_tasks_total{status="failed"}[1h])
)
```

### Scheduler claim contention

A high `contended` rate shows that two or more runners try to claim the same
tasks. A steady `empty` rate is normal: it shows that no task is ready.

```promql
sum by (outcome) (
  rate(cloacina_scheduler_claim_attempts_total[5m])
)
```

### Stale claim sweeps

A rate above zero shows that a runner stopped or lost its heartbeat. Read
the executor logs for that time.

```promql
rate(cloacina_scheduler_stale_claims_swept_total[5m])
```

### Graphs in the Degraded state

The supervisor sets a reactor to `Degraded` after 5 persist failures in a
row. The reactor goes back to `healthy` on the next success. This query
lists each graph that is `Degraded` now. To find the cause, read the
`*_persist_failures_total` counters by `kind`.

```promql
cloacina_component_health{component="reactor",state="degraded"} == 1
```

## Compiler metrics

The compiler gives the `cloacina_compiler_*` metrics on its own `/metrics`
endpoint. By default, this endpoint is on the `--bind` address
(`127.0.0.1:9000`), with `/health` and `/v1/status`.

### Counters

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_compiler_builds_total` | `status` | Cargo builds. `status` ∈ `ok`, `failed`, `timed_out`. The compiler leaves a timed-out row for the stale build sweeper. |
| `cloacina_compiler_sweep_resets_total` | — | Stale builds that the sweeper set back to `pending`, one for each row. A steady rate above zero shows compiler crashes or builds that hang. |
| `cloacina_compiler_describes_total` | `status` | Describes of packages built before the package metadata document existed, read from their stored build. `status` ∈ `ok`, `failed`. A failed describe is recorded on the package (`describe_error`). |
| `cloacina_compiler_interface_checks_total` | `status` | Rust packages in service built for another plugin interface, after their one rebuild from kept source. `status` ∈ `rebuilt` (the rebuild has this release's interface; no publish needed), `needs_new_build` (the package is marked; its team publishes again). |
| `cloacina_compiler_heartbeat_failures_total` | — | Heartbeat updates of a build that failed. If they fail again and again, `build_claimed_at` gets old and the sweeper takes the row back. |

### Histograms

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_compiler_build_duration_seconds` | — | Wall-clock duration of `execute_build`: from the start of the cargo process to the save of the artifact. The compiler records it for each result status. |

### Gauges

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_compiler_queue_depth` | `state` | Build queue size. `state` ∈ `queued`, `building`. The compiler reads the counts from the database at each sweep tick, so a crash does not make the value wrong. |

### Example PromQL: compiler build rate by status

```promql
sum by (status) (rate(cloacina_compiler_builds_total[5m]))
```

### Example PromQL: compiler build p95 duration

```promql
max(cloacina_compiler_build_duration_seconds{quantile="0.95"})
```

## Gaps

The server has no metric of the boundary events that a reactor rejects as
duplicates. For more data on computation graphs, read the logs and the routes
`/v1/health/graphs`,
`/v1/health/reactors` and `/v1/health/accumulators`.

## Add a metric

1. Describe the metric with `metrics::describe_counter!`,
   `describe_histogram!` or `describe_gauge!`. Put server metrics in
   `crates/cloacina-server/src/lib.rs`. Put engine metrics next to the code
   that records them. The global recorder collects them.
2. Keep the label values in a limited set. Use enums or values from package
   or tenant metadata. Never use event keys, raw paths or free user input.
3. For a workflow name, use `cloacina::metric_labels::workflow_label`. This
   function limits the values for each tenant.
4. For the tenant, use `DAL::tenant_label`.
5. Add a row to this page with a description for operators.
6. If the metric is for an alert or a dashboard, add an example PromQL query.
7. Before you push, run `angreal test metrics-format`. The CI job
   `metrics-format` in `.github/workflows/cloacina.yml` runs the same check.

The [release gate](../../contributing/release-gate/) reads this page. The
gate fails when the code has a metric name or label with no row here. The
gate also fails when this page has a row that no code describes or records.
If you remove a name or a label from this page after a release, add a
`CHANGELOG.md` entry.

## Related

- [Compiler and Server Deployment Runbook](../../how-to/service/compiler-deployment-runbook/): deploy and operate the binaries that give these metrics.
- [Performance Tuning](../../how-to/embed/running-embedded-in-production/): use these metrics to tune the system.
- [Observe Execution State](../../how-to/service/observe-execution-state/): the metrics that matter to a workflow author.
