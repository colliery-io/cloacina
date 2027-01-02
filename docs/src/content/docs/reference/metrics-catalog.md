---
title: "Metrics Catalog"
description: "Complete reference for every cloacina_* and cloacina_compiler_* Prometheus metric: name, type, labels, meaning, and example PromQL."
sidebar:
  order: 15
---

The server (`cloacina-server`) and the compiler (`cloacina-compiler`) give
their metrics at `GET /metrics`, in the Prometheus text format. The two
endpoints need no API key. If you set `--metrics-bind`, the binary serves
`/metrics` only on that address, and the main listener answers 404 for it.
`cloacinactl daemon` has no `/metrics` endpoint. Read its logs.

## Metric reference

Each metric name starts with `cloacina_`. Each label has a limited set of
values. No metric uses a task ID or a package name as a label. A new metric
must keep this rule: see [Add a metric](#add-a-metric).

Two labels come from names that a tenant or an operator chooses:

- `tenant` is the tenant schema of the runner that records the metric. The
  value is `public` for the default schema and for an embedded runner.
- `workflow` is the workflow name. The first 100 names of a tenant in a server
  process keep their name. The server counts each later name as
  `workflow="other"`. The set starts empty after a restart. The value is
  `unknown` when a task name has no workflow part.

The reactor and accumulator metrics of a reactor that runs on an agent also
have the label `tenant`: see [Reactors on agents](#reactors-on-agents).

A counter has at most tenants × 101 workflows × the `status` and `reason`
values series. If that is too many for your Prometheus, drop the `workflow`
label with a `metric_relabel_configs` `labeldrop` rule. Each metric with the
`tenant` label grows with the number of tenants. No setting limits it.

The server writes each histogram as a Prometheus summary, with no `_bucket`
series. Each label set is 9 series: 7 `quantile` values, `_sum` and `_count`.
For example, `cloacina_context_size_bytes` (`kind`, `tenant`) is 18 series for
each tenant that has run a task. A server test fails a metric with more than
64 label sets for one tenant (256 for the two API request metrics). A running
server has no such limit.

### Counters

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_workflows_total` | `status`, `reason`, `workflow`, `tenant` | Workflow executions. `status` ∈ `completed`, `failed`. `reason` is `ok` on success, `dependency_failed` on failure (a workflow fails only after a task fails). |
| `cloacina_tasks_total` | `status`, `reason`, `workflow`, `tenant` | Task attempts, counted where the result is written, for the in-process and the fleet executor. `status` ∈ `completed`, `failed`, `retried` (a retry is scheduled). `reason` is `ok`, or one of `task_error`, `timeout`, `validation_failed`, `infrastructure`, `context_load_failed`, `context_too_large`, `task_not_found`, `claim_lost`, `unknown`. A dispatch put off for capacity is not an attempt. |
| `cloacina_api_requests_total` | `method`, `status` | HTTP API requests. `method` is the HTTP verb; `status` is the numeric HTTP status. |
| `cloacina_tenants_file_applies_total` | `outcome` | Passes over a new tenants file ([The tenants file](../http-api/#the-tenants-file)). `outcome` ∈ `applied` (the file is applied), `refused` (the file is not valid; nothing is applied), `failed` (the apply of a tenant failed; the next read tries again). Only the replica that holds the lock of the file counts a pass. |
| `cloacina_scheduler_claim_attempts_total` | `outcome` | Task claim attempts. `outcome` ∈ `claimed`, `contended` (another runner holds the claim), `error` (the claim query failed; the task stays Ready), `empty` (a tick found no ready task). |
| `cloacina_scheduler_heartbeat_writes_total` | — | Successful heartbeat writes of the per-task heartbeat loop. Failed heartbeats are in the logs only. |
| `cloacina_scheduler_stale_claims_swept_total` | — | Stale claims that the sweeper released: one for each task whose runner heartbeat expired, reset to Ready. |
| `cloacina_supervisor_restarts_total` | `graph`, `component`, `reason` | Computation-graph supervisor restarts. `component` ∈ `reactor` or an accumulator name. `reason` ∈ `panic`, `error` (another terminated handle), `shutdown_timeout`. |
| `cloacina_accumulator_events_total` | `graph`, `accumulator`, `kind` | Events that accumulators processed. `kind` ∈ `passthrough`, `stream`, `polling`, `batch`. `graph` is `embedded` for a runtime with no DAL. |
| `cloacina_accumulator_checkpoint_writes_total` | `graph`, `accumulator` | Successful checkpoint writes (`CheckpointHandle::save`, `persist_boundary`). Failed writes are in the logs only. |
| `cloacina_accumulator_events_dropped_total` | `accumulator`, `kind` | Events that an accumulator of `#[passthrough_accumulator]`, `#[stream_accumulator]` or `#[batch_accumulator]` dropped because they do not deserialize to its event type. `kind` ∈ `passthrough`, `stream`, `batch`. Each drop also writes a warn log. |
| `cloacina_reactor_fires_total` | `graph`, `reactor`, `strategy` | Reactor fires. `strategy` ∈ `when_any`, `when_all`, `sequential`. |
| `cloacina_ws_messages_total` | `endpoint`, `direction` | WebSocket messages. `endpoint` ∈ `accumulator`, `reactor`; `direction` ∈ `in`, `out`. Ping and pong are not counted. |
| `cloacina_ws_auth_failures_total` | `reason` | Refused WebSocket upgrades. `reason` ∈ `ticket_expired`, `invalid_key` (the bearer API key is not valid), `tenant_mismatch`, `not_authorized`. |
| `cloacina_reactor_persist_failures_total` | `graph`, `reactor`, `kind` | Reactor state-persistence failures. `kind` ∈ `cache_serialize`, `dirty_serialize`, `seq_serialize`, `save`. After 5 failures in a row the reactor is `Degraded`, until the next success. |
| `cloacina_accumulator_persist_failures_total` | `graph`, `accumulator`, `kind` | Accumulator persist failures. `kind` ∈ `checkpoint`, `boundary`, `batch_buffer`. |
| `cloacina_accumulator_values_over_limit_total` | `accumulator`, `at` | Values over the value limit (`--reactor-value-max-bytes`) of a reactor. `at` ∈ `socket` (an injected event, dropped), `source` (an event of a stream source, dropped), `emit` (a value the accumulator gave, not sent to the reactor). |
| `cloacina_reactor_checkpoint_size_warnings_total` | `reactor` | Checkpoints of a reactor over the warning size (`--reactor-checkpoint-warn-bytes`). They are stored. For a reactor with its state in a database, each write of its state over the warning size. |
| `cloacina_reactor_checkpoints_over_max_total` | `reactor` | Checkpoints of a reactor over the maximum size (`--reactor-checkpoint-max-bytes`). They are not stored: the reactor runs on, shows as `degraded`, and nothing after its last stored checkpoint is durable. For a reactor with its state in a database, each refused write of its state. |
| `cloacina_reactor_metrics_left_out_total` | `reactor`, `kind` | What the worker of a reactor on an agent, or its agent, did not keep of the reactor's metrics for the server. `kind` ∈ `observation` (a histogram observation over the 4096 of one frame), `series` (a record to a series over the 2048 of one frame). Above zero: the histograms of the reactor have fewer observations than the worker made, or some of its series are short. |
| `cloacina_reactor_metrics_refused_total` | `reason` | Reactor metrics from an agent that the server did not record. `reason` ∈ `not_owner` (the agent is not the owner of the reactor at that epoch; one after a reactor moved is normal), `owner_not_read` (the database did not answer), `invalid` (the frame does not parse), `too_large` (too many series or observations), `unknown_series` (a series that the graph code does not record). An honest agent of this release causes only `not_owner` and `owner_not_read`. |
| `cloacina_context_merge_failures_total` | `kind` | Failures to merge dependency contexts. `kind` ∈ `parse` (fails the task as `ContextLoadFailed`), `merge` (counted; the task does not fail). |
| `cloacina_context_size_warnings_total` | `tenant` | Task contexts (returned or input) over the warning size (`--context-warn-bytes`, default 1 MiB) and not over the hard limit. Each one also writes a warn log with the task, the size and the largest keys. See [Context size limits](../../explanation/engine/context-management/#context-size-limits). |
| `cloacina_audit_write_errors_total` | — | Audit rows that the server could not write. The action ran; its audit row is missing. Alert on any increase. |
| `cloacina_fleet_agents_evicted_total` | — | Agents that the heartbeat sweeper removed after their heartbeat went stale (older than `--agent-liveness-misses` × the advertised interval). |
| `cloacina_fleet_agent_sockets_unregistered` | — | Gauge, per replica: agent delivery sockets with no roster row that the last sweeper tick closed. Such an agent registers again when its socket closes. Above zero after a database outage: the sweep removed live agents. |
| `cloacina_fleet_agent_sockets_closed_total` | — | Per replica: the counter of `cloacina_fleet_agent_sockets_unregistered`, so a scrape between two ticks sees each close. |
| `cloacina_fleet_work_reassigned_total` | — | Work packets that the sweeper moved from an evicted agent to a live agent. |
| `cloacina_fleet_dispatches_taken_over_total` | `outcome` | Dispatches of a stopped server replica (claim heartbeat older than 60 s) that another replica took. `outcome` ∈ `waiting` (the packet is open; this replica waits for the report), `stored_report` (the report came while no replica waited; this replica applies it), `lost` (no report comes; the stale-claim sweep sends the task again). Rises at each restart with fleet tasks in flight. |
| `cloacina_fleet_orphan_results_total` | — | Agent reports that no dispatch waited for. Counted when the stored report is deleted, about 15 minutes after it came. Each one is work that ran and was not used. |
| `cloacina_fleet_results_stored_for_replica_total` | `tenant` | Agent reports that came to a replica that did not wait for them, stored for the replica that dispatched the task. Above zero only with more than one replica: add the values of all replicas. |
| `cloacina_fleet_cancels_sent_total` | — | Cancels sent to an agent for a dispatch with no report in the task's time limit plus 30 seconds. The agent kills the worker process. |
| `cloacina_fleet_late_report_waits_total` | — | Result waits that went past the time limit plus 30 seconds because the agent still held the packet. The wait goes on for up to 15 minutes. |
| `cloacina_fleet_worker_starts_total` | `start` | Jobs that agents ran in a worker process. `start` ∈ `cold`, `warm` (a [warm worker](../../explanation/service/execution-agent-fleet/#warm-workers)). Inline jobs are not counted. |
| `cloacina_fleet_warm_workers_retired_total` | `reason` | Warm workers that agents ended. `reason` ∈ `idle`, `max_jobs`, `memory` (it held more memory after a job than its agent allows), `dirty` (a job changed the environment or left a process running), `pool_full`, `pressure` (the agent was above 80% of its memory), `dead`, `other`. A worker killed with its job is not counted. |
| `cloacina_fleet_refused_results_total` | `reason` | Agent reports refused because of their sender. `reason` ∈ `other_tenant` (the agent is in another tenant than the dispatch), `not_the_target` (the packet is not for that agent). The report changes no state. An honest agent does not cause one. |
| `cloacina_trigger_polls_total` | `outcome` | Polls of poll triggers. `outcome` ∈ `fire`, `skip`, `error` (the reason is in `last_poll_error`), `in_flight` (an interval skipped while the last poll runs). |
| `cloacina_fleet_polls_total` | `answer` | Polls of poll triggers sent to agents. `answer` ∈ `fire`, `skip`, `failed`, `missed`. |
| `cloacina_fleet_polls_missed_total` | `reason` | Polls with no answer. `reason` ∈ `no_build`, `no_agent`, `enqueue`, `no_answer` (none within `--fleet-poll-timeout-s` plus 10 s), `refused`, `bad_answer`. Sustained `no_agent`: the tenant has no agent of this release. |
| `cloacina_fleet_pool_scaled_total` | `direction` | Autoscaler changes of a pool's agent count. `direction` ∈ `up`, `down` (back to the min after `CLOACINA_AUTOSCALE_IDLE_S` idle). Only the replica that led the tick counts. |
| `cloacina_fleet_undecodable_packets_total` | `kind` | Work packets that an agent could not decode. `kind` ∈ `agent_work`, `agent_poll`. Above zero: the server and an agent run different versions. |
| `cloacina_fleet_refused_undecodable_total` | — | Undecodable reports that named a delivery row of another agent or tenant. An honest agent does not cause one. |
| `cloacina_priority_held_total` | `tenant` | Runs that started at a lower [priority](../../explanation/priority/) than asked, because the key or the package may not set that priority. |
| `cloacina_fleet_dispatch_deferred_total` | — | Dispatch tries put back because no agent could take the task. The task keeps its attempt count and is tried again after 2 s. Sustained growth: a tenant needs more agents. |
| `cloacina_fleet_artifact_fetch_refusals_total` | — | Dispatches that an agent refused because it could not fetch the package. The task waits, with no retry used, for up to `--fleet-artifact-fetch-wait-s` per attempt. Sustained growth: agents cannot reach the artifact route, or an artifact is gone. |
| `cloacina_fleet_secret_key_waits_total` | — | Dispatches of a task that binds a secret, put back because the agent had no one-time key left. Sustained growth: look for `key replenish` warnings in the agent log. |
| `cloacina_builds_running` | — | Live build Jobs (or containers) after the last tick of the fleet loop, maintenance builds included. |
| `cloacina_builds_waiting` | — | `pending` packages that did not start on the last tick because of a cap: 4 builds for each tenant, or `CLOACINA_TENANT_COMPILER_MAX_BUILDS` for all. While the server cannot read the queue of a tenant, that tenant keeps its last number for 5 minutes. |
| `cloacina_build_jobs_started_total` | — | Build Jobs (or containers) that the fleet loop started. |
| `cloacina_build_jobs_failed_total` | `reason` | Builds that ended with no result. `reason` ∈ `oom` (memory limit), `deadline` (the deadline of the Job), `exit` (an other end: each retry counts, and so does the last end after 2 retries), `gone` (a `building` package with no build, set back to `pending`), `refused` (the `[metadata.build]` of the package is over a cap of the server, and the server did not start the build). |
| `cloacina_delivery_outbox_sweep_runs_total` | — | Sweep passes of the delivery-outbox sweeper. |
| `cloacina_delivery_outbox_sweep_redeliveries_total` | — | Outbox rows that a sweep pass delivered again. |
| `cloacina_delivery_refused_acks_total` | — | Delivery acks that named a row of another recipient or tenant. One from an evicted agent is normal. |
| `cloacina_delivery_refused_subscriptions_total` | `reason` | Delivery upgrades refused for the recipient. `reason` ∈ `unknown_agent`, `other_tenant`, `other_key`, `no_owner`, `no_tenant`, `unknown_recipient`. |
| `cloacina_alert_webhook_sent_total` | `event` | Alert webhook requests answered with 2xx. `event` ∈ `failed`, `completed`, `cancelled`. See [Alert on a Failed Run](../../how-to/service/alert-on-a-failed-run/). |
| `cloacina_alert_webhook_failed_total` | `reason` | Alert webhook sends that failed and will be tried again. `reason` ∈ `timeout`, `status`, `transport`, `load`. |
| `cloacina_alert_webhook_dropped_total` | `reason` | Alerts given up. `reason` ∈ `attempts` (`--alert-webhook-max-attempts`), `expired` (24 hours after the run ended), `invalid`. Each one is an alert that nobody got. |
| `cloacina_reactor_firings_total` | `graph`, `reactor` | `reactor_firings` rows written, one for each fire. |
| `cloacina_reactor_firings_pruned_total` | — | Reactor firing rows that retention removed. |
| `cloacina_reactor_predicate_errors_total` | `reactor` | Subscription predicates that failed to evaluate. The subscription tries the firing again on the next tick. |
| `cloacina_reactor_predicate_dead_letters_total` | `reactor` | Firings given up after the predicate failed 5 times in a row. The subscription is degraded and moves past the firing. |
| `cloacina_scheduler_tasks_abandoned_total` | — | Tasks that the sweeper marked `Failed` with an `ABANDONED:` error: after the last recovery that the cap allows, or after 48 hours in `Running` with no claim. |
| `cloacina_auth_login_attempts_total` | `outcome` | Local-login attempts. `outcome` ∈ `ok`, `denied` (unknown user, wrong password or disabled account; the three are not told apart), `throttled` (refused before the password check). A sustained `denied` rate is a credential-stuffing signal. |
| `cloacina_auth_login_lockouts_total` | `scope` | Local-login lockouts, once when the lock starts. `scope` ∈ `username`, `ip`. |
| `cloacina_python_import_interrupted_total` | — | Python package imports that hung and were interrupted. The interpreter stayed usable. |
| `cloacina_retention_rows_deleted_total` | `table` | Rows that the retention job removed, over all schemas. `table` ∈ `workflow_executions`, `task_executions`, `task_execution_metadata`, `contexts`, `execution_events`, `recovery_events`, `schedule_executions`, `delivery_outbox`, `workflow_execution_package_pins`, `task_attempt_errors`, `task_attempt_outputs`. Only the replica with the retention lock counts. |
| `cloacina_retention_errors_total` | — | Retention passes over one schema that failed. Sustained growth: run history is not removed. |

### Histograms

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_api_request_duration_seconds` | `method`, `status` | Handler duration of HTTP API requests. |
| `cloacina_workflow_duration_seconds` | — | Workflow execution duration, from start to finalize. |
| `cloacina_task_duration_seconds` | — | Task attempt duration, from the start of its dispatch to the result. For a fleet task it includes the hand-off and the wait for the report. |
| `cloacina_context_size_bytes` | `kind`, `tenant` | Serialized size of a task context. `kind` ∈ `result`, `input`. The task row also has `context_size_bytes`. |
| `cloacina_accumulator_emit_duration_seconds` | `graph`, `accumulator` | Emit latency of an accumulator event, from the merge channel to the checkpoint. |
| `cloacina_reactor_fire_duration_seconds` | `graph`, `reactor` | Duration of the compiled graph body, with no cache lookup or persistence. |

### Gauges

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_active_workflows` | `tenant` | Workflow executions in `Pending` or `Running`. Read from the database at each scheduler tick, so it stays correct across crashes. Sum the tenants for the server total. |
| `cloacina_active_tasks` | `tenant` | Task executions in `Running`, read as for `cloacina_active_workflows`. |
| `cloacina_scheduler_runs_failing_readiness` | `tenant` | Active executions whose task readiness update failed on the last scheduler pass. Such a run does not move on. The log has an `ERROR` line when the error starts or changes, and an `INFO` line when it ends. |
| `cloacina_waiting_tasks` | `tenant`, `pool`, `priority` | Tasks that wait for capacity: `Ready` and past their `waiting_since`. `pool` is the pool the task names (`default` with none); `priority` is `0` to `10`. A tenant with no pools and no priorities has the one series `pool="default", priority="5"`. Ageing does not change `priority`. Read every 5 seconds. A fleet task put off for capacity, or held because agents cannot fetch its package, counts the whole time. In process, a task that waits for a free executor slot counts. A task in a retry backoff counts from the due time of the retry. |
| `cloacina_oldest_waiting_task_age_seconds` | `tenant`, `pool`, `priority` | Seconds since the oldest waiting task began to wait; `0` when none waits. A deferral for capacity does not restart it. |
| `cloacina_schedule_lag_seconds` | `tenant` | Seconds since the oldest `next_run_at` of the enabled cron schedules that are not paused; `0` when none is due. An enabled schedule past its `end_date` also shows as lag: disable it. |
| `cloacina_component_health` | `graph`, `component`, `state` | `1` on the current state of each `(graph, component)`, `0` on the others. `state` ∈ `healthy`, `degraded`, `starting`, `stopped`, `crashed`. |
| `cloacina_accumulator_buffer_depth` | `graph`, `accumulator` | Buffer size of `batch` and stateful `stream` accumulators. `passthrough` and `polling` give `0`. |
| `cloacina_reactor_cache_age_seconds` | `graph`, `reactor`, `source` | Age of the last emission of each source in the reactor input cache. A silent source shows a growing age. |
| `cloacina_ws_connections_active` | `endpoint` | Open WebSocket connections. `endpoint` ∈ `accumulator`, `reactor`. |
| `cloacina_fleet_pool_agents_desired` | `tenant`, `pool` | The agent count that the autoscaler wants for the pool on the last tick ([How a pool scales](../../explanation/service/execution-agent-fleet/#how-a-pool-scales)). Only the leader replica sets it, with the autoscaler on. |
| `cloacina_fleet_pool_agents_ready` | `tenant`, `pool` | Live agents of the pool on the last tick. |
| `cloacina_fleet_pool_cpu_requested_millis` | `tenant`, `pool` | CPU in millicores of the pool's tasks in flight and waiting. `0` when the agents report no CPU total. |
| `cloacina_fleet_pool_cpu_offered_millis` | `tenant`, `pool` | CPU in millicores that the live agents of the pool report. |
| `cloacina_fleet_pool_memory_requested_bytes` | `tenant`, `pool` | Memory of the pool's tasks in flight and waiting. |
| `cloacina_fleet_pool_memory_offered_bytes` | `tenant`, `pool` | Memory that the live agents of the pool offer to tasks. |
| `cloacina_pool_secret_missing` | `tenant`, `pool` | `1` when the agents of the pool wait for a Secret that is not in the tenant namespace, else `0` ([Give a pool its own Secrets](../../how-to/service/deploy-an-execution-agent-fleet/#give-a-pool-its-own-secrets)). The Kubernetes actuator sets it from the pod status and the pod events. Only the leader replica sets it. Sum the series to count the pools with a missing Secret. |
| `cloacina_tenants_file_valid` | — | `1` when the last tenants file that this replica checked is valid, `0` when the server refused it. |
| `cloacina_tenants_file_last_applied_timestamp_seconds` | — | Unix time of the last apply of the tenants file by this replica. |
| `cloacina_tenants_file_undeclared` | `kind` | Tenants (`kind="tenant"`) and pools (`kind="pool"`) that are not declared: a file declared them and the file no longer lists them, or a pool of a declared tenant that the file does not list. The server removes none of them. Set after each apply. |
| `cloacina_fleet_pool_waiting_tasks` | `tenant`, `pool` | The pool's `Ready` tasks on no agent, on the last tick. |
| `cloacina_fleet_pool_waiting_unplaceable_tasks` | `tenant`, `pool` | Waiting tasks that request more than one agent of the pool holds. They do not scale the pool. Raise the pool's limits or lower the request. |
| `cloacina_fleet_poll_floor_tenants` | — | Tenants that the fleet loop keeps at one agent or more: each has a poll trigger or a reactor. Set by the leader replica. |
| `cloacina_python_runtime_wedged` | — | `1` when a hung import holds the embedded Python interpreter, else `0`. While `1`, Python loads hang or fail and `/ready` answers 503: restart the process. |
| `cloacina_delivery_outbox_open` | — | Outbox rows with no ack (`pending` and `delivered`). Sustained growth: no live agent for the recipient, or the relay does not drain. |

## Reactors on agents

On a server without single trust a reactor runs in a worker process on an
agent of its tenant. The worker has no metrics endpoint: its agent sends what
the worker recorded on its delivery WebSocket, and the server records it. The
server's `/metrics` shows these metrics for such a reactor. Each has the
labels of its row and the label `tenant` (the tenant of the agent):

- `cloacina_accumulator_buffer_depth`
- `cloacina_accumulator_checkpoint_writes_total`
- `cloacina_accumulator_emit_duration_seconds`
- `cloacina_accumulator_events_dropped_total`
- `cloacina_accumulator_events_total`
- `cloacina_accumulator_persist_failures_total`
- `cloacina_accumulator_values_over_limit_total`
- `cloacina_component_health`
- `cloacina_reactor_cache_age_seconds`
- `cloacina_reactor_checkpoint_size_warnings_total`
- `cloacina_reactor_checkpoints_over_max_total`
- `cloacina_reactor_fire_duration_seconds`
- `cloacina_reactor_fires_total`
- `cloacina_reactor_firings_total`
- `cloacina_reactor_metrics_left_out_total`
- `cloacina_reactor_persist_failures_total`
- `cloacina_supervisor_restarts_total`

With `--single-trust` the server records them itself, with no `tenant` label.

- A worker that dies loses the counts of its last two seconds or so.
- A gauge of a reactor that stopped or moved to another agent keeps its last
  value.
- Each replica records what the agents connected to it send. With several
  replicas, add the values of all replicas.
- Two tenants can have a reactor of the same name: select by `tenant`.

## Example PromQL queries

The server writes histograms as summaries, so read the `quantile` label. Each
server process gives its own quantile: use `max` to see the worst process.

```promql
# Task throughput, and the workflow failures by reason
sum(rate(cloacina_tasks_total[5m]))
sum by (reason) (rate(cloacina_workflows_total{status="failed"}[5m]))

# Task and API p95 duration
max(cloacina_task_duration_seconds{quantile="0.95"})
max by (method) (cloacina_api_request_duration_seconds{quantile="0.95"})

# Failed runs, by workflow and tenant
sum by (tenant, workflow) (increase(cloacina_workflows_total{status="failed"}[15m])) > 0
```

Alerts on a backlog and on late schedules:

```promql
# A task has waited for capacity for more than 5 minutes
cloacina_oldest_waiting_task_age_seconds > 300

# The waiting tasks of each pool and priority: size a pool by this
sum by (tenant, pool, priority) (cloacina_waiting_tasks)

# A cron schedule is more than 2 minutes past its due time
cloacina_schedule_lag_seconds > 120

# Each graph whose reactor is Degraded now; read *_persist_failures_total by kind
cloacina_component_health{component="reactor",state="degraded"} == 1

# A reactor on an agent whose checkpoint is over the maximum: nothing new is durable
sum by (tenant, reactor) (increase(cloacina_reactor_checkpoints_over_max_total[5m])) > 0
```

A high `contended` rate of `cloacina_scheduler_claim_attempts_total` shows
that two or more runners try to claim the same tasks. A steady `empty` rate is
normal. A rate of `cloacina_scheduler_stale_claims_swept_total` above zero
shows that a runner stopped or lost its heartbeat.

## Compiler metrics

The compiler gives the `cloacina_compiler_*` metrics on its own `/metrics`
endpoint. By default, this endpoint is on the `--bind` address
(`127.0.0.1:9000`), with `/health` and `/v1/status`.

### Counters

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_compiler_builds_total` | `status` | Cargo builds. `status` ∈ `ok`, `failed`, `timed_out`. The compiler leaves a timed-out row for the stale build sweeper. |
| `cloacina_compiler_sweep_resets_total` | — | Stale builds that the sweeper set back to `pending`. A steady rate above zero shows compiler crashes or builds that hang. |
| `cloacina_compiler_describes_total` | `status` | Describes of packages built before the metadata document existed, from their stored build. `status` ∈ `ok`, `failed` (recorded as `describe_error`). |
| `cloacina_compiler_interface_checks_total` | `status` | Rust packages built for another plugin interface, after their one rebuild from kept source. `status` ∈ `rebuilt`, `needs_new_build`. |
| `cloacina_compiler_heartbeat_failures_total` | — | Failed heartbeat updates of a build. If they go on, the sweeper takes the row back. |

### Histograms

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_compiler_build_duration_seconds` | — | Duration of a build, from the start of cargo to the save of the artifact, for each result status. |

### Gauges

| Name | Labels | Description |
|------|--------|-------------|
| `cloacina_compiler_queue_depth` | `state` | Build queue size. `state` ∈ `queued`, `building`. Read from the database at each sweep tick. |

```promql
sum by (status) (rate(cloacina_compiler_builds_total[5m]))
max(cloacina_compiler_build_duration_seconds{quantile="0.95"})
```

## Add a metric

1. Describe the metric with `metrics::describe_counter!`,
   `describe_histogram!` or `describe_gauge!`. Put server metrics in
   `crates/cloacina-server/src/lib.rs`. Put engine metrics next to the code
   that records them.
2. Keep the label values in a limited set. Never use event keys, raw paths or
   free user input.
3. For a workflow name, use `cloacina::metric_labels::workflow_label`. For the
   tenant, use `DAL::tenant_label`.
4. Add a row to this page with a description for operators.
5. Before you push, run `angreal test metrics-format`. It sends each
   `/metrics` output to `promtool check metrics`. The CI job `metrics-format`
   runs the same check.

The [release gate](../../contributing/release-gate/) reads this page. The
gate fails when the code has a metric name or label with no row here. It also
fails when this page has a row that no code describes or records. If you remove a name
or a label from this page after a release, add a `CHANGELOG.md` entry.

## Related

- [Compiler and Server Deployment Runbook](../../how-to/service/running-the-compiler/): deploy and operate the binaries that give these metrics.
- [Performance Tuning](../../how-to/embed/running-embedded-in-production/): use these metrics to tune the system.
- [Observe Execution State](../../how-to/service/observe-execution-state/): the metrics that matter to a workflow author.
