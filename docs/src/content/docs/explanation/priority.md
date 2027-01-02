---
title: "Priority"
description: "How a workflow and a task carry a priority, the order in which waiting work is dispatched, ageing, and who may set which priority"
sidebar:
  order: 46
---

## The scale

A priority is an integer from 0 to 10. 0 is the highest priority, 10 the
lowest. Work that sets no priority has priority 5.

A workflow has a priority, and a task can have its own (see the
[macro reference](../../reference/macros/) and
[`WorkflowBuilder`](../../reference/python-api/workflow-builder/)).

## The order of waiting work

A task waits when it is ready to run and no slot is free for it. Waiting
tasks are dispatched by the priority of the task's workflow, then the task's
own priority (by default its workflow's), then the time waited, longest
first. So work that sets no priority is dispatched oldest first.

Priority orders the queue only: a task that runs is never stopped to make
room for more important work. Each tenant has its own queue, so a priority
in one tenant has no meaning in another.

## Ageing

Waiting work ages, so work at a low priority runs in the end. For each
ageing interval a task has waited, both of its priorities improve by one in
the order, never past 0. The interval is two minutes by default. A task at
priority 10 is level with a new task at priority 5 after ten minutes, and at
the top of the order after twenty. So a load of history at priority 9 lets
each free slot go to the daily work first, and still moves forward.

Ageing changes the order only. The stored priority does not change, and the
API shows the stored one. The interval is `--priority-aging-interval-s` on
a server (`0` switches ageing off), and
`DefaultRunnerConfig::builder().priority_aging_interval(..)` embedded.

## Ask for a priority on a run

A manual run can ask for a workflow priority (`--priority`, or `priority` in
the run request). It replaces the declared priority for that run, and is
held to the limit of the caller's own key.

## Give a schedule a priority

A named instance and a backfill can be created with a workflow priority.
Each of their runs gets it, held to the limit of the schedule's creator as
that limit is when the run starts. With no priority, the runs get the
declared one. A backfill retry keeps the priority of the backfill it retries.

## The limit of a tenant

Each tenant has one limit: the best priority that its work can have. A
platform admin sets it ([API](../../reference/http-api/#the-priority-limit-of-a-tenant),
`cloacinactl tenant priority-limit`, or `max_priority` in the
[tenants file](../../reference/tenants-file/#tenant)), and each member of the
tenant can read it. The default is 0, which is no limit.

The limit holds all the work of the tenant at the start of each run: a run
that a person starts, a run of a schedule, and the priorities that a package
declares for its workflow and its tasks. With the limit 4, a run that asks for
2 runs at 4, and a run that asks for 7 runs at 7. The limit of the person
below applies too. The stricter of the two limits applies.

## Who may set which priority

A principal has a limit: the highest priority it may set. By default
`admin` and a platform admin may set 0 to 10, `write` 5 to 10, and `read`
and `agent` none.

### A limit on a key

A key ([Manage API Keys](../../how-to/service/manage-api-keys/#give-a-key-its-own-priority-limit))
or an OIDC mapping rule ([Configure OIDC SSO](../../how-to/service/configure-oidc-sso/))
can carry its own limit in place of its role's. A key's limit is no better
than that of the admin who sets it. A change applies to the key's next
request on every server, and to the next run of each package and schedule
the key set a priority for.

### Held, not refused

A run that asks for a priority above a limit is not refused. It runs at
the limit, and the answer (`priority_notice`), the server log, the audit
event and `cloacina_priority_held_total` say so.

### The limit of a publisher and of a creator

A package declares its priorities in its code, and a schedule is created
with one. Their runs start later, with no principal in the request. So the
server records who published the package and who created the schedule, and
at each run start holds the declared or asked priority to that principal's
limit as it is then:

- A key: its own limit, else its role's. A revoked or expired key has the
  default of the role it had.
- An OIDC user: the current mapping rules, run on the groups and email of
  their newest login session in the tenant; with no session or no matching
  rule, the default of the role they had.
- A local account: the default of its role now, or of the role it had if it
  is disabled or deleted.
- No record of the publisher: the default of `write`.

So a package published by a key limited to 5 that declares priority 2 runs at
5. When the key's limit is raised to 0, its next run is at 2, with no new
publish. The audit event `priority.held` is written when a held run's given
priority changes, not at each run; the last given priority is kept in the
database, so a restart or a second server writes no repeat.

An embedded program has no principals. A priority it declares or asks for is
given as asked.

## In process and on a fleet

In process, each pass of the scheduler orders all waiting tasks again, so a
more important task that became ready later goes ahead of a backlog.

On a fleet, a task that fits no agent now is put off for two seconds and
keeps its place in the order. While a task with a better priority is put
off, the worse tasks of its [pool](../service/execution-agent-fleet/#agent-pools)
are not dispatched, until they have aged level with it: the room that frees
next is for the better task. Tasks with the same priorities never hold each
other back, so work that sets no priority packs onto agents in arrival
order.

The `priority` label of `cloacina_waiting_tasks` is the stored workflow
priority, not the aged one.

## See also

- [CLI reference](../../reference/cli/): `--priority`, `--max-priority`.
