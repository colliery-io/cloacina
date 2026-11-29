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
runners. This page explains how that avoids running a task twice and how a
task of a dead runner is recovered.

## Claims

Before a runner runs a task, it claims it: it writes its own id into the
task's `claimed_by` with one conditional update that matches only while
`claimed_by` is empty
(`claim_for_runner`, `crates/cloacina/src/dal/unified/task_execution/claiming.rs`).
One runner's update matches; every other runner's matches no row, and that
runner skips the task.

A claim that fails with a database error is not run: the task stays `Ready`
and unclaimed, and the scheduler picks it again on its next pass. Running
without a claim would run with no heartbeat and with final writes that match
no row.

Claims are on by default (`enable_claiming`). A program that is sure it is
the only runner can turn them off.

## Heartbeats

A claim alone is not enough: a runner that claims a task and then crashes
leaves the task `Running` under its id, and nobody else touches it.

So while a runner runs a task it refreshes the task's `heartbeat_at` every
`heartbeat_interval` (10 s by default). The heartbeat also checks that
`claimed_by` is still the runner's own. When another runner has taken the
claim, the heartbeat answers `ClaimLost`, and the runner cancels the task:
the task's future is dropped at its next await point, and a task that holds
a `TaskHandle` can see the cancel and clean up. A task that ignores the
cancel still cannot finish twice: its final write is guarded by the claim
and matches no row.

## The stale-claim sweep

Each runner runs a sweep every `stale_claim_sweep_interval` (30 s). It finds
tasks whose heartbeat is older than `stale_claim_threshold` (60 s), clears
the claim and sets them back to `Ready`. The next scheduling pass gives them
to any runner. The sweep is the only recovery path for tasks; cron schedules
that were missed have their own recovery.

A sweep that has just started does nothing for one threshold. Before that it
has not watched the heartbeats long enough to tell a dead runner from a live
one.

With the defaults, a runner that crashes loses its tasks to another runner
60 to 90 seconds after its last heartbeat. Keep the threshold several times
the heartbeat interval, so a slow heartbeat is not read as a crash, and keep
the sweep interval below the threshold. The comparison uses wall-clock
times, so keep clock skew between hosts small.

A recovered task runs again from the start. Its input is built again from
its dependencies' stored outputs; nothing of the lost attempt is kept. Tasks
must be idempotent.

## What a runner needs

- **PostgreSQL.** SQLite is a file on one host with one writer at a time; it
  is not a shared point for runners on several hosts. See
  [Database Backends](../database-backends/).
- **The same workflows.** Each runner must have every workflow registered,
  compiled in or loaded from the shared package registry.
- **An id.** Each executor makes a UUID for its claims. `runner_id` and
  `runner_name` add readable names to the log spans.

The settings are on `DefaultRunnerConfig::builder()`; see the
[configuration reference](../../../reference/configuration/).

## How a claimed task runs

The dispatcher hands every task to one executor, the default executor. Claims
decide which runner takes a task; the executor decides how it runs. On an
embedded runner the default is `default`, the in-process executor. On
`cloacina-server` it is `fleet`: the server claims the task and sends it to
an agent of the tenant (see
[the agent fleet](../execution-agent-fleet/)). The server runs tasks in its
own process only with `--single-trust` and `--default-executor default`.

## API Server Replicas: Shared State and Readiness

Several `cloacina-server` replicas behind a load balancer need no session
affinity. Each piece of state they share is in PostgreSQL:

- **WebSocket tickets** are rows. A ticket made on one replica is redeemed on
  another, once: the redeem is a conditional update.
- **OIDC login state** (state, nonce, PKCE verifier) and login sessions are
  rows, so the callback and a refresh can reach any replica.
- **Key revocations** reach every replica by a Postgres notice, and within
  30 seconds without it (the key cache's TTL). See
  [Security Model](../security-model/#how-fast-a-revocation-reaches-every-replica).
- **The agent roster** is the `fleet_agents` table. Registration and
  heartbeats can reach any replica; a dead agent is removed by a conditional
  delete, so one replica takes each reclaim.
- **Work packets** are rows of the delivery outbox, sent by the replica that
  holds the agent's WebSocket.
- **Task results** can reach any replica. A replica with no wait for a
  result stores it, and the replica that waits takes it. See
  [a report can reach any server replica](../execution-agent-fleet/#a-report-can-reach-any-server-replica).
- **Tenant runners** run on every replica: each replica keeps a runner for
  each tenant (see
  [A tenant's runner is always live](../multi-tenancy/#a-tenants-runner-is-always-live)),
  so each tenant has one cron scheduler per replica. A scheduler takes a due
  fire with one update of the schedule row that matches only while
  `next_run_at` is not after its clock and moves `next_run_at` on; the other
  replicas' updates match no row. Tasks are claimed as above.
- **Cron schedules** are one row per workflow, expression and time zone
  (unique index `idx_schedules_cron_identity`; named instances are not in
  it). Each replica's reconciler registers them with
  `ON CONFLICT DO NOTHING`, so replicas that load a package together make one
  row. A registration of a row that exists keeps its `next_run_at` and
  `last_run_at`.
- **Migrations** run at start for `public` and each tenant schema, each
  schema in one transaction under an advisory lock (`pg_advisory_xact_lock`,
  key `8111042`). Replicas that start together migrate each schema once. A
  replica does not start while a tenant schema cannot be migrated; the error
  names the tenant. A replica also migrates a tenant schema when it first
  opens the tenant, under the same lock.
- **Loops that one replica must drive** (the fleet's autoscaler and
  reconcile, the retention loop) take an advisory lock each tick. The
  retention deletes are idempotent, so two passes in one interval do
  no harm.
- **Reactors** run on one replica each, the owner, recorded in the database.
  An accumulator WebSocket that reaches another replica is redirected to the
  owner (`307`) before the upgrade. An event injected through another
  replica is forwarded to the owner, or written to the outbox when no owner
  address is published, so it is slow but not lost.
- **The one-time secret keys of the agents** are in the table
  `fleet_agent_keys`. A key that an agent posts to a replica goes into the
  one pool of the agent. The replenish count of the heartbeat is the same on
  each replica. A dispatch takes a key with a delete of its row, so two
  replicas never wrap secrets to the same key. When the agent has no key
  left, the task waits with the reason `secret_keys` and keeps its attempt.
  See [Secrets](../secrets/#delivery-to-the-fleet-per-execution-envelope-wrap).

**Readiness covers the platform only.** `GET /ready` checks the database. A
tenant's broken graph does not fail it: that would mark every replica not
ready at once and take the whole service out of the load balancer. Broken
graphs show in `GET /v1/health/graphs` and the metrics. `GET /health` is a
liveness check of the process.

**State held by one replica:**

- **The wait for a fleet result** is in the memory of the dispatching
  replica, and the dispatch is recorded on the task row. When the replica
  stops, another one takes over the wait 60 to 75 seconds later. See
  [A replica that stops](../execution-agent-fleet/#a-replica-that-stops-another-one-takes-over-the-wait).

## See also

- [Cron Scheduling](../../engine/cron-scheduling/)
- [Task Execution](../../engine/dispatcher-architecture/)
- [Dispatcher Architecture](../../engine/dispatcher-architecture/)
- [The agent fleet](../execution-agent-fleet/)
