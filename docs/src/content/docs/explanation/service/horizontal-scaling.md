---
title: "Horizontal Scaling"
description: "How several runners and several server replicas share one PostgreSQL database without running a task twice: atomic claims, heartbeats, the stale-claim sweep, and the state each replica shares"
sidebar:
  order: 40
---

Several runners can use one PostgreSQL database: several embedded programs,
or several `cloacina-server` replicas. Every runner runs the same scheduling
loop and sees the same ready tasks. They coordinate only through the
database: no leader for task work, no consensus protocol, no traffic between
runners.

## Claims

Before a runner runs a task, it claims it: it writes its own id into the
task's `claimed_by` with one conditional update that matches only while
`claimed_by` is empty and the task is `Ready`
(`claim_for_runner`, `crates/cloacina-storage/src/dal/unified/task_execution/claiming.rs`).
One runner's update matches; every other runner's matches no row, and that
runner skips the task. A runner that comes to the claim after another runner
has run the task and released its claim also matches no row: the task is no
longer `Ready`, and it does not run again.

Each replica's scheduling pass reads the waiting tasks and makes the ones whose
dependencies are met `Ready`. Two passes can read the same task. The write
matches only while the task still waits (`NotStarted` or `Pending`), so a pass
that comes after another replica has made the task `Ready`, run it and
completed it changes nothing: the task is not made `Ready` a second time.

A claim that fails with a database error is not run: the task stays `Ready`
and the scheduler picks it again on its next pass. Running without a claim
would run with no heartbeat and with final writes that match no row.

Claims are on by default (`enable_claiming`). A program that is sure it is
the only runner can turn them off.

## Heartbeats

A runner that claims a task and then crashes leaves the task `Running` under
its id. So while a runner runs a task it refreshes the task's
`heartbeat_at` every `heartbeat_interval` (10 s by default), and checks that
`claimed_by` is still its own. When another runner has taken the claim, the
heartbeat answers `ClaimLost` and the runner cancels the task: its future
is dropped at its next await point, and a task that holds a `TaskHandle`
can see the cancel. A task that ignores the cancel still cannot finish
twice: its final write is guarded by the claim.

## The stale-claim sweep

Each runner runs a sweep every `stale_claim_sweep_interval` (30 s). It finds
tasks whose heartbeat is older than `stale_claim_threshold` (60 s), clears
the claim and sets them back to `Ready`. The sweep is the only recovery path
for tasks; missed cron schedules have their own recovery. A sweep that has
just started does nothing for one threshold, because it has not yet watched
the heartbeats long enough to tell a dead runner from a live one.

With the defaults, a runner that crashes loses its tasks to another runner
60 to 90 seconds after its last heartbeat. Keep the threshold several times
the heartbeat interval, so a slow heartbeat is not read as a crash, and keep
the sweep interval below the threshold. The comparison uses wall-clock
times, so keep clock skew between hosts small.

When a runner cannot write the end of a task, it keeps the claim and stops
the heartbeat, so the sweep recovers the task as after a crash.

The sweep also ends a task that is `Running` with no claim and has had no write
for 48 hours. A server or a runner of version 0.15.0 or before can leave such a
row when a database write fails. The task becomes `Failed` with an
`ABANDONED:` error, and its run ends by the normal rules. The sweep does not run
it again: without a claim, nothing tells if the first run of the task has
stopped.

A recovered task runs again from the start, from its dependencies' stored
outputs; nothing of the lost attempt is kept. Tasks must be idempotent.

## What a runner needs

PostgreSQL, and every workflow registered, compiled in or loaded from the
shared package registry. Each executor makes a UUID for its claims;
`runner_id` and `runner_name` add readable names to the log spans. The
settings are on `DefaultRunnerConfig::builder()`
([configuration reference](../../../reference/configuration/)). On
`cloacina-server` the claimed task goes to an agent of the tenant
([the agent fleet](../execution-agent-fleet/)).

## API Server Replicas: Shared State and Readiness

Several `cloacina-server` replicas behind a load balancer need no session
affinity. Each piece of state they share is in PostgreSQL:

- **WebSocket tickets, OIDC login state and login sessions** are rows, so
  any replica can redeem a ticket (once) or take a callback or refresh.
- **Key revocations** reach every replica by a Postgres notice, and within
  30 seconds without it. See
  [Security Model](../security-model/#how-fast-a-revocation-reaches-every-replica).
- **The agent roster** is the `fleet_agents` table; a dead agent is removed
  by a conditional delete, so one replica takes each reclaim.
- **Work packets** are rows of the delivery outbox, sent by the replica that
  holds the agent's WebSocket.
- **Task results** can reach any replica
  ([a report can reach any server replica](../execution-agent-fleet/#a-report-can-reach-any-server-replica)).
- **Tenant runners** run on every replica
  ([A tenant's runner is always live](../multi-tenancy/#a-tenants-runner-is-always-live)),
  so each tenant has one cron scheduler per replica. A scheduler takes a due
  fire with one update of the schedule row that matches only while
  `next_run_at` is not after its clock and moves `next_run_at` on; the other
  replicas' updates match no row.
- **Cron schedules** are one row per workflow, expression and time zone
  (unique index `idx_schedules_cron_identity`; named instances are not in
  it), registered with `ON CONFLICT DO NOTHING`, so replicas that load a
  package together make one row and keep its `next_run_at` and
  `last_run_at`.
- **Migrations** of `public` and each tenant schema run in one transaction
  per schema under an advisory lock (`pg_advisory_xact_lock`, key
  `8111042`), at start and when a replica first opens a tenant, so each
  schema migrates once. A replica does not start while a tenant schema
  cannot be migrated; the error names the tenant.
- **Loops that one replica must drive** (the fleet's autoscaler and
  reconcile, the retention loop) take an advisory lock each tick.
- **Reactors** run on the tenant's agents, not on a replica. The table
  `reactor_assignments` has the owner agent and the epoch of each reactor.
  Every replica runs the placement, and one update with a compare on the
  epoch decides which one sends the start. A checkpoint is stored by the
  replica that holds the owner agent's WebSocket, in the table
  `reactor_checkpoints` of the tenant's schema, and any replica answers
  the reactor API from what is stored. See
  [Reactors on agents](../execution-agent-fleet/#reactors-on-agents).
- **Reactors with `--single-trust`** run on one replica each, the owner,
  through a Postgres advisory lock. Another replica redirects an accumulator
  WebSocket to the owner
  ([WebSocket protocol](../../../reference/websocket-protocol/)), and
  forwards an injected event to it, or to the outbox when the owner has
  published no address.
- **The one-time secret keys of the agents** are one table, and a dispatch
  takes a key with a delete of its row, so two replicas never wrap secrets
  to the same key
  ([Secrets](../secrets/#delivery-to-the-fleet-per-execution-envelope-wrap)).

**Readiness covers the platform only.** `GET /ready` checks the database. A
tenant's broken graph does not fail it: that would mark every replica not
ready at once and take the whole service out of the load balancer. Broken
graphs show in `GET /v1/health/graphs` and the metrics.

**State held by one replica:** the wait for a fleet result is in the memory
of the dispatching replica. When the replica stops, another one takes over
the wait 60 to 75 seconds later; after a database outage, 60 seconds after
the database is back at the earliest. See
[A replica that stops](../execution-agent-fleet/#a-replica-that-stops-another-one-takes-over-the-wait).

## See also

- [Cron Scheduling](../../engine/cron-scheduling/)
- [Dispatcher Architecture](../../engine/dispatcher-architecture/)
