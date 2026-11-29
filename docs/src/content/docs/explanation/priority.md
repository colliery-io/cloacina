---
title: "Priority"
description: "How a workflow and a task carry a priority, the order in which waiting work is dispatched, ageing, and who may set which priority"
sidebar:
  order: 46
---

## The scale

A priority is an integer from 0 to 10. 0 is the highest priority, 10 the
lowest. Work that sets no priority has priority 5.

A workflow has a priority. A task can have its own.

## The order of waiting work

A task waits when it is ready to run and no slot is free for it: no free
slot in the in-process executor, or no agent of its pool with room on the
[agent fleet](../service/execution-agent-fleet/).

Waiting tasks are dispatched in this order:

1. The priority of the task's workflow.
2. The task's own priority. A task that sets none has the priority of its
   workflow.
3. The time the task has waited, longest first.

Work that sets no priority is all at 5, so it is dispatched oldest first.

Priority orders the queue only. A task that runs is never stopped to make
room for more important work.

Each tenant has its own queue. A priority in one tenant has no meaning in
another.

## Ageing

Waiting work ages, so work at a low priority runs in the end. For each
ageing interval a task has waited, both of its priorities improve by one in
the order, never past 0. The interval is two minutes by default. A task at
priority 10 is level with a new task at priority 5 after ten minutes, and at
the top of the order after twenty.

Ageing changes the order only. The stored priority of the execution and its
tasks does not change, and the API shows the stored one.

On a server the interval is `--priority-aging-interval-s`
(`CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS`, default `120`; `0` switches
ageing off). In an embedded program it is
`DefaultRunnerConfig::builder().priority_aging_interval(..)`.

## Declare a priority

In Rust:

```rust
#[workflow(name = "nightly_history_load", priority = 8)]
pub mod nightly_history_load {
    use super::*;

    #[task(id = "extract")]
    pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    // Ahead of the other tasks of workflows at priority 8.
    #[task(id = "publish", dependencies = ["extract"], priority = 2)]
    pub async fn publish(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }
}
```

In Python:

```python
with cloaca.WorkflowBuilder("nightly_history_load") as builder:
    builder.priority(8)

    @cloaca.task(id="extract")
    def extract(context):
        return context

    @cloaca.task(id="publish", dependencies=["extract"], priority=2)
    def publish(context):
        return context
```

A value outside 0 to 10 is a compile error in Rust and a `ValueError` in
Python.

## Ask for a priority on a run

A manual run can ask for a workflow priority. It replaces the declared
priority for that run: `cloacinactl workflow run orders --priority 2`, or
`"priority": 2` in the body of `POST .../workflows/{name}/execute`. The
answer, the executions list and the execution detail carry
`"priority": {"asked": 2, "given": 2}` and a `priority_notice` when the two
differ.

## Give a schedule a priority

A named instance and a backfill can be created with a workflow priority
(`--priority` on `cloacinactl instance create` and `backfill create`, or
`priority` in the body of `POST .../instances` and `POST .../backfills`).
Each of their runs gets it, held to the limit of whoever created the
schedule, as that limit is when the run starts. A schedule created with no
priority gives its runs the declared priority. A backfill retry keeps the
priority of the backfill it retries.

## Who may set which priority

A principal has a limit: the highest priority it may set. The limit comes
from its role, unless its key or its OIDC mapping rule carries its own.

| Role | May set by default |
|---|---|
| `admin`, platform admin | 0 to 10 |
| `write` | 5 to 10 |
| `read`, `agent` | none |

### A limit on a key

A tenant admin sets a key's own limit when it creates the key
(`cloacinactl key create --max-priority N`, or `max_priority` on
`POST /v1/tenants/{tenant_id}/keys`) or later (`key set-priority`, or
`PATCH /v1/tenants/{tenant_id}/keys/{key_id}`). The limit is 0 to 10 and no
better than the caller's own limit (else `403 priority_above_limit`). A
`read` or `agent` key sets no priority, so it cannot carry a limit (`400`).
A change applies to the key's next request on every server, and to the next
run of each package and schedule the key set a priority for.

### A limit on an OIDC mapping rule

A rule of `CLOACINA_OIDC_MAP` takes a third field after the role: the highest
priority a login that the rule matches may set.

```bash
CLOACINA_OIDC_MAP="group:acme-ops=acme:write:2;domain:acme.com=acme:write"
```

A member of `acme-ops` may set 2 to 10; any other person of the domain has
the default of `write`. A third field that is not a whole number from 0 to
10 stops the server at start. A local account has the default of its role.

### Held, not refused

A run that asks for a priority above its key's limit is not refused. It runs
at the limit, and the server says so: `priority_notice` in the answer (which
`cloacinactl` prints as a warning), a warning in the server log, the fields
`priority_asked`, `priority_given` and `priority_lowered` on the
`workflow.run` audit event, and `cloacina_priority_held_total{tenant}`.

### The limit of a publisher and of a creator

A package declares its priorities in its code, and a schedule is created
with one. Their runs start later, with no principal in the request. So the
server records who published the package and who created the schedule, and
at each run start holds the declared or asked priority to that principal's
limit as it is then:

- A key: its own limit, else its role's. A platform admin key may set 0. A
  key that is revoked or expired has the default of the role it had.
- A person who signs in with OIDC: the current mapping rules, run on the
  groups and email of their newest login session in the tenant. With no
  session, or when no rule maps them to the tenant any more, the default of
  the role they had.
- A local account: the default of its role now; a disabled or deleted
  account, the default of the role it had.
- A package with no record of its publisher: the default of `write`.

So a package published by a key limited to 5 that declares priority 2 runs at
5. When the key's limit is raised to 0, its next run is at 2, with no new
publish. A package an admin published runs at what it declares.

The upload answer gives `priority_limit`, the limit its runs are held to now.
Once the package is built, the workflow detail shows `priority` with `asked`
(what the code declares) and `given` (what its runs get now). A held run
writes the audit event `priority.held` when its given priority changes, not
at each run. The last given priority is kept in the database, so a restart
or a second server writes no repeat.

A run that asks for a priority itself is held to the limit of its own key
instead.

An embedded program has no principals. A priority it declares or asks for is
given as asked.

## In process and on a fleet

In process, a task that finds no free executor slot stays in the queue. The
next pass of the scheduler orders all waiting tasks again, so a more
important task that became ready later goes ahead of a backlog.

On a fleet, a task that fits no agent now is put off for two seconds and
keeps its place in the order. While a task with a better priority is put
off, the worse tasks of its [pool](../service/execution-agent-fleet/#agent-pools)
are not dispatched: the room that frees next is for the better task. A worse
task is held back only until it has aged level with the better one. Tasks
with the same priorities never hold each other back, so work that sets no
priority packs onto agents in arrival order.

## Watch the queue

The gauges `cloacina_waiting_tasks` and
`cloacina_oldest_waiting_task_age_seconds` carry a `priority` label: the
stored workflow priority of the task, `0` to `10`. Ageing does not change it.
`sum by (tenant, priority) (cloacina_waiting_tasks)` shows how much work of
each priority waits.

## Loads of history

A load of history can put thousands of tasks in a tenant's queue. Give the
workflow that loads history a low priority, for example
`#[workflow(priority = 9)]`, or run it with `--priority 9`. Each slot that
frees then goes to the daily work first. Ageing still moves the load
forward: after eight minutes of waiting a task of the load is level with new
work at the default priority.

## See also

- [Macro reference](../../reference/macros/): `#[workflow(priority = N)]` and
  `#[task(priority = N)]`.
- [Python `@task`](../../reference/python-api/task/).
- [CLI reference](../../reference/cli/): `--priority`, `--max-priority`.
- [Security model](../service/security-model/): roles and limits.
