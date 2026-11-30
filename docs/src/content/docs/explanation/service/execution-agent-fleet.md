---
title: "The Agent Fleet"
description: "How cloacina-server sends tasks to cloacina-agent processes that hold no database connection: dispatch, results, failover, pools, placement, worker processes, scaling and polls"
sidebar:
  order: 45
---

The agent fleet moves task execution off the server onto `cloacina-agent`
processes. An agent holds no database connection. The server stays the only
process that writes the database; an agent fetches a package, runs a task
and reports the result.

The fleet is the server's default executor. Every task runs on an agent of
its tenant, and the server loads packages from their metadata only, so no
tenant code runs in the server process (see
[Tenant code and the server process](../security-model/#tenant-code-and-the-server-process)).
The server runs tasks in its own process only with `--single-trust` and
`--default-executor default`.

This design keeps tenant code away from the server's credentials, lets
execution grow apart from the server, and lets tasks run on machines that
must not reach the database.

## The pieces

| Component | Role |
|---|---|
| `cloacina-server` | Claims a ready task, picks an agent, sends the work, writes the result. |
| `cloacina-agent` | Registers, fetches the package, runs the task in a worker process, reports the result. |
| `cloacina-compiler` | Builds and describes the packages the agents load. |
| Delivery outbox | A table of work packets, each sent to its agent over the agent's delivery WebSocket and acked by the agent. |

## How a task reaches an agent

On the server:

1. **Claim.** The fleet executor claims the task with the same atomic claim
   as the in-process executor (see [Horizontal Scaling](../horizontal-scaling/#claims)),
   so one replica owns it.
2. **Pin the version.** An execution is pinned when it starts, to the
   loaded package version whose workflow made its task rows; the pin is
   written in the transaction that writes those rows. An execution started
   before this rule, or one whose loaded version was deleted as it started,
   has no pin: its first dispatch pins the version that is active then.
   Every task of the execution uses the pinned version, also when another
   version becomes active. If the pinned version
   is deleted, the task fails. The pin covers the artifact that an agent
   runs, the dependencies of the task (step 4), and the retry policy, time
   limit and placement of the task. These come from the metadata document
   that the server keeps with the pinned version. The scheduler uses the
   edges of the pinned version to decide when a task is ready. A version with
   no stored task list or no document uses the loaded (active) version for
   what it does not have. An execution with no pin yet (its first task is not
   dispatched) uses the loaded version.
3. **Pick an agent.** It picks a live agent of the task's tenant and pool,
   with a free slot, room for the task's CPU and memory requests, and an
   architecture that can run the pinned build (see
   [How a task is placed](#how-a-task-is-placed)). An agent only ever gets
   work of the tenant its key belongs to. When no agent can take the task,
   the task waits: it stays `Ready`, keeps its attempt count, and is tried
   again after 2 seconds. Waiting for room never fails a task.

   A task whose execution binds a secret also waits when the chosen agent
   has **no one-time secret key left**. The server takes the placement back.
   The task stays `Ready` with its attempt count, and the server tries it
   again after 2 seconds, with the wait reason `secret_keys`. The keys of all
   agents are in one table that each server replica reads. So a key that an
   agent posts through one replica serves a dispatch from another replica.
   The next heartbeat of the agent fills the pool again (see
   [the secrets page](../secrets/#delivery-to-the-fleet-per-execution-envelope-wrap)).
   `cloacina_fleet_secret_key_waits_total` counts these waits.
4. **Build the input.** It builds the task's input context from its
   dependencies' outputs with the same code as the in-process executor, so a
   task sees the same input on an agent as in process.
5. **Send.** It registers a wait for the result, keyed by the task, and
   writes a work packet (task, context, package digest, time limit, pool,
   requests, the `inline` mark) to the outbox for the chosen agent. The
   replica that holds the agent's WebSocket pushes it.

On the agent:

6. **Check the architecture.** The agent refuses a packet built for another
   target triple than its own, also though the server picked it for its
   triple.
7. **Fetch.** It fetches the package by digest, once per digest: a Rust
   package's library, or a Python package's source and vendored dependencies,
   and the bundled providers. If the fetch fails, the task goes back to
   `Ready` with its attempt count and is sent again after 2 to 30 seconds,
   for up to `--fleet-artifact-fetch-wait-s` (default 300) per attempt; past
   that the attempt fails.
8. **Run and report.** It runs the task in a
   [worker process](#worker-processes-and-limits), holds it to its time and
   memory limits, and posts the result. A post that fails for a passing
   reason (no connection, a time limit, `5xx`, `408`, `429`) is sent again
   with a backoff of 1 s, doubled up to 15 s, until the server's wait for the
   result is over: the time limit, plus 30 seconds, plus the late window of
   15 minutes (see [Time limits and retries](#time-limits-and-retries)). The
   result keeps the task's slot while it is sent. The agent acks the packet
   only after the result is delivered or the wait is over, so an open outbox
   row means work in flight.

The server hands the result to the same result handler the in-process
executor uses, so state writes, retries and stored outputs are the same
wherever the task ran.

### A report can reach any server replica

The wait for a result is in the memory of the replica that dispatched the
task, but the agent posts to the server's service address. A replica with no
wait for the result stores it in the `fleet_result_inbox` table and answers
`200`. The insert sends a Postgres notice; the replica that waits takes the
row (a delete, so one replica gets it). Each replica also reads the inbox
for its waits every 5 seconds, in case a notice is lost. If the report
cannot be stored, the server answers `5xx` and the agent sends it again.
The replica that stores a report counts it in
`cloacina_fleet_results_stored_for_replica_total`, by the tenant of the agent.
The sum over the replicas tells how often a report reaches a replica that did
not dispatch its task.

A stored report resolves only its own dispatch, the final write is made by
the executor that holds the claim, and a report that no replica waits for
changes nothing; it is deleted after about 15 minutes.

### A replica that stops: another one takes over the wait

A restart or a rolling upgrade stops the replica that waits, while the
agent keeps running the task. So the executor also records the dispatch on
the task row: the packet's `dispatch_id` and outbox row, next to its claim.

Every 15 seconds each fleet executor looks for rows of its tenant with a
recorded dispatch and a claim heartbeat older than 60 seconds:

- **The packet is not acked yet, or its report is stored.** The executor
  takes the claim (a compare-and-set, so one replica wins) and waits in the
  place of the stopped replica, until the start time plus the time limit
  plus 30 seconds. The task finishes once, on its first dispatch.
- **The packet is acked and no report is stored.** No report will come: an
  agent stores its report before it acks. The executor clears the record,
  and the stale-claim sweep makes the task `Ready`. It runs again, once.

A takeover comes 60 to 75 seconds after the replica stops. A replica that
stops between writing the packet and recording the dispatch leaves no
record; that task can run twice. A graph firing has no task row: a replica
that stops ends its firings.

### A packet the agent cannot decode

A packet the agent cannot read (the server and the agent are of different
versions) gives it no task id. The agent sends
`POST /v1/agent/undecodable` with the id of the outbox row and its error.
The server ends the wait with a failure that names the agent, both versions
and the error, and the task's retry policy decides what follows.

### Who may act as an agent

An agent row has an owner: the tenant and the API key that registered it.

- **Register.** With no `agent_id` the server assigns one. An id that
  another tenant or key holds is refused (`409 agent_id_taken`). The key that
  holds an id may register it again, as an agent does when it reconnects.
- **Heartbeat, result, key top-up, delivery socket.** Accepted only from the
  key that holds the agent (`404 agent_not_registered`,
  `403 agent_access_denied`).
- **Result.** A result counts only from the agent the packet is addressed
  to, in the packet's tenant, with the packet's `dispatch_id`. Any other is
  refused and counted in `cloacina_fleet_refused_results_total`.

Agents that share one key are one owner and can act as each other. The
Kubernetes actuator gives every agent of a tenant the same key.

## Multi-architecture dispatch

A Rust package is native code and runs only on the architecture it was
built for. So a package can have more than one build: the primary build in
`workflow_packages`, and one row per extra target triple in
`package_artifacts`.

- **A Rust package** can run on the triple of the primary build and on each
  triple with a `package_artifacts` row. The compiler builds the primary for
  its own triple and records it in the package's metadata document
  (`target_triple`). A package built before that record is taken to be of
  the server's own triple. Agent selection keeps only agents of those
  triples, and the packet carries the build for the chosen agent's triple.
- **A Python package** runs from source. With no vendored native wheels it
  runs on any agent. A package with native wheels records the platforms they
  are for and runs only on agents of those platforms.

## Liveness and dead-agent reclaim

Agents send a heartbeat on the interval the server gives them at
registration (`--agent-heartbeat-interval-s`, default 15 s). After
`--agent-liveness-misses` missed beats (default 3, about 45 s) the server
marks the agent dead and moves its work: every outbox row addressed to it
and not acked goes to a live agent of the same tenant and is sent again. If
no agent is live, the rows stay, and the executor's wait drives a retry.

A live agent keeps its packets: each heartbeat names the packets it works
on, and the server renews them, so a packet is not sent again while its
agent works on it. A packet that arrives twice starts no second run.

The moved packet keeps its task and its `dispatch_id`, so the wait gets the
new agent's result and the task completes with no workflow failure. A
removed agent is no longer registered: a result it posts later is refused.

### After a database outage

While the database is away no heartbeat is written, so when it comes back
every agent's last heartbeat is old. A sweep that fails marks the database
as away, and nothing is evicted. The first sweep that reads the database
again starts a hold of one liveness window: no agent is evicted, and no work
is moved, until the hold ends. Each live agent sends heartbeats in that
window and keeps its place and its packets. An agent that is still silent
when the hold ends is evicted as usual. A sweep that fails during the hold
marks the database as away again, and the hold starts again at the next
good sweep. Each replica keeps its own hold.

New work goes only to agents with a recent heartbeat, so an agent that has
not sent one since the return gets no new work during the hold. The cost: an
agent that died during the outage stays in the roster one window longer, and
its open packets are moved one window later.

### An evicted agent whose socket is still open

An agent can still be evicted while it is alive: a replica that started
after the database came back saw no outage, holds nothing, and evicts each
agent whose heartbeat is older than the window. The server places work only
on agents in the roster, so an evicted agent gets no work, even with its
delivery socket open.

An evicted agent finds out from its next heartbeat: the server answers
`404 agent_not_registered`. The agent then logs one warning, closes its
delivery socket and registers again under the same id. It uses the reconnect
backoff: 1 s, doubled up to 30 s. The backoff starts again at 1 s when the
server took a heartbeat of the lost session. The tasks in flight of the agent
continue, and report under that id. A `500` on a heartbeat is not a lost
session: the agent keeps the session and tries again at the next beat.

On each sweeper tick, each replica therefore compares the agent sockets it
holds with the roster. It closes the socket of each agent that has no roster
row, and writes one warn log line per socket with the agent id. The agent's
session ends with its socket; the agent registers again under the same id,
connects again and gets work. The gauge
`cloacina_fleet_agent_sockets_unregistered` counts the sockets the last tick
of a replica closed, and the counter `cloacina_fleet_agent_sockets_closed_total`
counts every socket the replica's sweep closed. A tick that cannot read the
roster closes nothing.
`/ready` does not count these agents: a server replica stays ready while an
agent is out of the roster.

## Time limits and retries

- **The time limit is per task**: `timeout_seconds` on the task, else
  `--fleet-task-timeout-s` (default 300). No task gets more than
  `--fleet-task-timeout-max-s` (default 86400); a task that asks for more
  gets the maximum, with a warning.
- **The agent enforces it.** The clock starts when the worker has loaded the
  package (a load longer than 20 seconds comes off the limit). Past the
  limit the agent kills the worker and every process the task started, and
  reports a timeout. The server waits for the limit plus 30 seconds, then
  gives up and sends the agent a cancel.
- **A result the agent still holds is waited for.** After the cancel, if the
  agent still holds the packet (its outbox row is not acked and the agent's
  heartbeat renewed the row in the last 60 seconds), the server waits on, up
  to 15 minutes more. A task still running stops on the cancel, and the
  agent acks its packet with no report. A result the agent finished but
  could not deliver (the server or its database was away) is still
  delivered, and the server takes that report of the dispatch as if it had
  come in time: the task gets its result. A read of the row
  that fails (the database is away) counts as "holds". Each such wait is
  counted in `cloacina_fleet_late_report_waits_total`. A packet that was
  never pushed, is acked, or whose renewals stop ends the wait as before.
- **The retry policy is the task's own**, as in process. A failure arrives
  as `agent failure (<class>): <the task's error>`, so a retry condition
  reads what the task wrote.

What recovery means:

- **It is failover, not checkpointing.** A task that runs again starts from
  the beginning.
- **Two copies can be alive at once.** When the server's wait ends with no
  report, it sends a cancel and the agent kills the worker. When an agent is
  declared dead, or the dispatching server stops, no cancel is sent: the
  first agent, if it lives, runs the task to its time limit. A task that
  writes outside its context must be safe to run twice, also at the same
  time. A task marked `inline` is never stopped.
- **A late report changes nothing.** It counts only for its own dispatch,
  and only while the dispatching server holds the claim.
- **Detection time** is about `heartbeat interval × misses`. Lower both for
  faster failover, at the cost of more heartbeat traffic.

## Pluggable actuators & substrate guard

The server can run a tenant's agents for it. The control loop decides how
many agents each pool should have; an actuator makes it so on one substrate:

| Actuator (`CLOACINA_FLEET_ACTUATOR`) | What it does |
|---|---|
| `none` (default) | Nothing: you run agents yourself. |
| `docker` | Starts and stops labelled agent containers on the local Docker daemon. For one user only: no namespaces, no network policy. |
| `kubernetes` | Runs one agent Deployment per pool in the tenant's namespace, `cloacina-tenant-<t>`, with a NetworkPolicy and hardened pods. |

The actuator is checked at start and fails closed: `docker` refuses to start
inside Kubernetes or with no Docker socket, `kubernetes` refuses outside a
cluster. A wrong actuator stops the server instead of scaling the wrong
thing.

Each actuator mints a key of role `agent` for the tenant and gives it to the
agents with the server's URL; the agents register as a hand-started agent
does. Docker gives each container its own key and revokes it when the
container stops. Kubernetes keeps one key per tenant in a Secret, names it on
each pool's pod template (so a new key rolls the pods), and rotates it before
it expires (see [Key expiry](../security-model/#key-expiry)). Every list,
start and scale is scoped to one tenant. Keys the actuator mints are named
`agent:<tenant>:<uuid>`; do not give that prefix to a key of your own.

The Kubernetes pods pass a PodSecurity `restricted` namespace: uid `10001`,
no capabilities, a read-only root filesystem with `emptyDir` home and
`/tmp`, `RuntimeDefault` seccomp, and no service account token. The tenant's
NetworkPolicy denies all ingress and allows egress to cluster DNS and the
server only; with it on, a server that cannot write it does not start. The
policy is a second line: the server's own checks are the tenant boundary.
An agent has no health endpoint, so the pods have no probes; the server
tracks liveness by heartbeat. What a task can reach in such a pod is in the
[Security Model](../security-model/#what-a-task-can-reach-on-its-agent).

## Agent pools

A tenant's managed agents are in pools. A pool is a set of agents of one
size: CPU and memory requests and limits, slot count, image, service account
and extra egress rules. On Kubernetes each pool is a Deployment.

Every tenant has a pool `default`, sized by the server-wide agent settings
(`CLOACINA_AGENT_*`) and bounded by the tenant's agent limit. A platform
admin adds and sizes other pools through the
[pool API](../../../reference/http-api/#agent-pools).

An agent gives its pool when it registers (`--pool`, `CLOACINA_AGENT_POOL`;
the actuator sets it); an agent with none is in `default`. A task names its
pool with `pool = "large"` on
[`#[task]`](../../../reference/macros/#pool-and-requests) or
[`@task`](../../../reference/python-api/task/#pool-and-requests); a task with
none runs in `default`. A task runs only on agents of its pool. It never
moves to another pool because its own is full: it waits.

### How a task is placed

A task may request CPU and memory (`cpu = "4"`, `memory = "32Gi"`). The
server packs tasks onto a pool's agents by these requests.

**What an agent offers.** An agent reports its CPU and memory and its slot
count (`max_concurrency`) when it registers: on Kubernetes what its pool
gives the pod (the limit, else the request), on Docker the container's
limits, by hand `--cpu` and `--memory`. Each agent keeps
`--reserved-memory` (default 128Mi) for itself and offers the rest.

**What is in use.** The server records, on the task rows, the tasks placed on
each agent and not yet reported, so every replica sees the same sum of
requests.

**What a task counts for.** A task with a request counts its request. A task
with no request counts one slot's share of the agent (the total divided by
`max_concurrency`). On an agent that reports no totals, tasks count by slots
only.

**The rule.** A task can go to an agent that is live, of its tenant and pool,
can run the package, has a free slot (the slot count caps the agent whatever
the requests say), and has free CPU and memory for the task. Of those, the
server picks the agent with the least free memory, so agents with the most
room stay free for large tasks; between equals, the one with most free
slots.

Example: pool agents of 32Gi each offer 32Gi less 128Mi. One agent runs a
24Gi task and three 2Gi tasks. A second 24Gi task does not fit there; it goes
to another agent with 24Gi free, or it waits.

**Two replicas and the last free room.** Each replica writes its placement
on the task row, then reads the agent's sum again. If the sum is over what
the agent holds, it takes its placement back and its task waits. So an agent
never gets two tasks on the same room.

**A memory request is also the task's limit** (see below). Set it to the
task's peak. A CPU request decides placement only; it caps nothing.

Graph firings name no pool and request nothing: they go to `default` and
count by slots.

### Worker processes and limits

An agent runs each task in a worker process: the agent binary started again
as a worker. The agent fetches the package and unwraps the task's secrets;
the worker loads the package, runs the task and hands the result back over a
pipe. The work packet, the secrets and the package paths go in on the
worker's stdin, never in its arguments or environment. The worker has no API
key and makes no request to the server. It has its own `TMPDIR`, emptied
after each task. Its output goes to the agent's log, with the task's ids.

**A task's memory limit** is its memory request. A task with no request gets
what the agent offers divided by `max_concurrency` (the agent's `--memory`,
else its cgroup limit, less the reserve). With neither, there is no limit.

**What is enforced:**

| What | How |
|---|---|
| Memory of one task | Every 250 ms the agent reads the memory of each worker and the processes it started (on Linux `RssAnon` + `RssShmem`), and kills the worker over its limit. The task fails with `task exceeded its memory limit of <limit>`; other tasks go on. |
| Memory of the agent | Above 80% of the agent's memory it ends its largest idle warm worker; above 95% an idle one if any, else its largest worker (`the agent ran out of memory`). |
| The kernel's OOM kill | Each worker sets `oom_score_adj` to 1000, so the kernel picks a worker, not the agent. |
| Time | The worker is killed at the task's [time limit](#time-limits-and-retries). |
| A cancel | The agent kills the worker and reports nothing. |
| Address space, files, processes, CPU time | `setrlimit` on the worker (Linux), as a backstop. |
| A crash | A segmentation fault or an abort ends the worker only: `the task's worker process ended with no result`. |

A kill is a `SIGKILL` to the worker's process group: the task cannot clean
up.

**What is not enforced:**

- **CPU.** Tasks of one agent share its CPU; a busy task slows its
  neighbours. Workers run at `nice` 5, so the agent's heartbeat keeps going.
- **Memory between two reads.** A task that grows faster than 250 ms can
  reach the pod's limit first. With cgroup v2 the kernel may then kill the
  whole container, the agent too, unless the kubelet sets
  `singleProcessOOMKill: true`.
- **Mapped files** are not counted; memory shared after a `fork` is counted
  for each process.
- **A cgroup per worker.** A restricted pod has a read-only cgroup
  filesystem, so the agent does not make one.
- **A process that leaves the process group** is not killed with the worker.
- **Outside Linux** there is no `setrlimit` and no OOM score.

**An inline task** (`inline = true`) runs in the agent process. It saves a
process start and, for Python, an interpreter start and an import. It gives
up the memory limit, the kill (at its limit the agent stops waiting and
frees the slot, but the body runs on) and the separation (a crash takes the
agent down). Its requests still count for placement. Use it for short,
small, frequent tasks.

#### Warm workers

Loading the package is most of what a task in a worker costs. So after a
task the worker waits, package loaded, for the next work of the same key: the
same kind (task, graph firing or poll), the same package digest, the same
tenant and the same memory limit. A warm worker never runs work of another
tenant, package or version.

Measured on a development machine (debug build, median of 20 runs), a small
Rust task took about 790 ms in a new worker and about 9 ms in a warm one; a
one-module Python task about 95 ms and 2 ms.

| Shared between two tasks of one warm worker | Not shared |
|---|---|
| The loaded package: statics, module-level state (a cache, a client, a global). | Files in `TMPDIR`: checked and cleared after each task. |
| Threads a task left running. | The environment: a task that changes it ends its worker. |
| Files written outside `TMPDIR`. | Processes: a task that leaves one ends its worker. |
| Memory left allocated: it counts for the next task's limit. | Secrets: each task gets only its own. |

A warm worker ends when it is idle for `--warm-worker-idle-seconds` (60),
after `--warm-worker-max-jobs` runs (100; a replacement loads first, so no
task waits for the load), when it holds more than
`--warm-worker-max-memory-percent` (50) of its limit after a task, when its
task changed the environment, left a process or was killed, when the agent
has more than `--warm-workers` idle workers (default: the slot count), or
when the agent is above 80% of its memory. `--warm-workers 0` turns warm
workers off. Idle warm workers hold no slot, but their memory counts for the
agent.

#### Graph firings

`--fleet-graph-firings` says where an agent runs a graph firing:

- **`inline` (default).** In the agent process, with the package loaded once.
  No memory limit, no kill, and a crash takes the agent down.
- **`worker`.** In a worker process, with the limits above; its memory limit
  is a no-request task's share.

Inline is the default because a reactor waits for each firing before the
next, and a firing in a new worker pays a worker start and a package load:
about 210 ms for a small Rust graph in a new worker, against about 0.2 ms
inline once loaded. Warm workers bring the worker case to about 2 ms after
the first firing. An inline firing shares a process only with its own
tenant's work, as the agent belongs to the tenant.

Either way the accumulators, the input cache and the reactor's state stay on
the server, and a firing carries no secrets. Its time limit is
`--fleet-task-timeout-s`.

A firing gets the result wait of a task: its time limit plus 30 seconds,
then the cancel. If the agent still holds the packet after the cancel, the
server waits on for the report, up to 15 minutes more, as for a task (see
[Time limits and retries](#time-limits-and-retries)). A firing the agent
finished while the server or its database was away is then reported late,
and that report is the firing's result. The reactor waits for its firing
meanwhile, so during an outage it fires again only after that wait. Each
such wait is counted in `cloacina_fleet_graph_late_report_waits_total`.

### Which waiting task gets the room that frees

The waiting tasks of a tenant are dispatched in [priority](../../priority/)
order. In each pass the tasks look for an agent in that order, so free room
goes to the first task that fits. While a task with a better priority is put
off, worse tasks of its pool wait until they have aged level with it. Tasks
of the same priority never hold each other back: a small task still passes
a large one that waits for room. A running task is never stopped for more
important work.

### What a publish checks

When the tenant's runner loads a package (for a Rust package, after the
build), it checks each task against the tenant's pools. The package is
refused when a task names a pool the tenant does not have, or requests more
CPU or memory than one agent of its pool can hold (the pool's limit, else
its request; for memory less the 128Mi reserve). A refused package is not
loaded: its build status is `failed` and its build error names the task, the
pool and the numbers. Fix the task or the pool and publish again.

A pool for agents you start by hand needs a row too: create it with
`max_agents` 0, so the server starts no agents for it.

### What pools do not do

- **The tenant's agent limit is for `default` only.** Each other pool has its
  own `min_agents` and `max_agents`, set by a platform admin.
- **No CPU cap on a task.**

### How a change of settings reaches the agents

The control loop reads the pools' settings each tick
(`CLOACINA_AUTOSCALE_INTERVAL_S`, default 30 s), and the Kubernetes actuator
applies each pool's Deployment. A changed image, resource, slot count or
service account changes the pod template, so Kubernetes rolls the
Deployment; old agents drain first ([Stopping an agent](#stopping-an-agent)).
A changed egress rule changes the NetworkPolicy only. If the settings cannot
be read, the actuator changes nothing for that tenant on that tick.

### Cloud identity and network reach

A pool's identity settings are generic: there is no code for one cloud.

- `service_account_name` and `service_account_annotations`: the actuator
  makes the ServiceAccount in the tenant namespace, and the pool's pods run
  as it. Workload identity systems read an annotation on it.
- `pod_labels` and `pod_annotations`: added to the pod template. The labels
  the actuator sets itself cannot be set.
- `automount_service_account_token`: `false` unless set. Set it to `true`
  only for an identity system that needs that token.
- `extra_egress`: CIDR blocks, with optional ports, the pods may reach as
  well as DNS and the server. CIDR blocks only, not host names.

An identity token that a webhook injects is added to the pod, not to the
Deployment, so the actuator's apply leaves it. The pod's `fsGroup` (`10001`)
lets the non-root agent read it. See
[Give a pool a cloud identity](../../../how-to/service/deploy-an-execution-agent-fleet/#give-a-pool-a-cloud-identity).

## Capacity limits & autoscaling

Two numbers bound a tenant's pool `default`:

- **The agent limit**, the ceiling: `CLOACINA_DEFAULT_MAX_AGENTS` (default
  4), unless a platform admin sets one for the tenant. A tenant cannot raise
  it.
- **`desired_count`**, the target, in `[0, limit]`. A tenant moves it by one
  through the [fleet API](../../../reference/http-api/#tenant-agent-fleet);
  a new tenant starts at `min(CLOACINA_INITIAL_AGENTS, CLOACINA_DEFAULT_MAX_AGENTS)`.
  The autoscaler moves it in `[CLOACINA_AUTOSCALE_FLOOR, limit]`.

After the autoscaler, the same loop makes the actual count match the desired
one through the actuator. `CLOACINA_AUTOSCALE=false` stops automatic scaling
but keeps that reconcile.

The autoscaler is in Cloacina and not a Kubernetes HPA because its signal is
per tenant and per pool (the tasks that wait and what they request), which
an HPA cannot see.

### How a pool scales

Each tick, for each pool of each tenant:

1. **Waiting work**: the pool's ready tasks on no agent.
2. **What does not fit**: they are packed, largest first, onto the free room
   of the live agents.
3. **Up**: what is left is packed into empty agents of the pool's size, and
   the count goes up by that many in one step, up to the max. Agents still
   starting count, so a tick does not add twice. No cooldown.
4. **Down**: a pool with nothing in flight and nothing waiting for
   `CLOACINA_AUTOSCALE_IDLE_S` (300 s), and no scale-down in the last
   `CLOACINA_AUTOSCALE_COOLDOWN_S` (60 s), goes back to its min.
5. **Step down**: a pool with work but an idle agent and nothing waiting
   loses one agent after the idle time, then one per cooldown, down to its
   min.

The work is read again just before a scale-down is written. The agents that
go are idle ones first, busy ones last: on Kubernetes the actuator sets
`controller.kubernetes.io/pod-deletion-cost` on the pods first; on Docker it
stops the idle agents' containers by id.

| Pool | min | max |
|---|---|---|
| `default` | `CLOACINA_AUTOSCALE_FLOOR` (0); at least 1 for a tenant with a poll trigger or a Python polling accumulator | the tenant's agent limit |
| another pool | its `min_agents`, else its `max_agents` | its `max_agents` |

**Scale to zero.** A pool with min 0 has no agent until work comes. The task
waits, and the next tick starts an agent: the first run comes one tick plus
an agent start later.

**A task larger than one agent** of its pool cannot be helped by more agents:
it does not scale the pool.

**A pool at its max.** The autoscaler writes the reason on the waiting
tasks' `wait_reason`: `pool_at_max`, or `tenant_agent_limit` for `default`.

The pool state (count, idle since, last scale-down) is in the database, with
the database clock, so the rules hold whichever replica leads a tick. One
replica leads each tick, through a Postgres advisory lock, so two replicas
never scale one tenant at once. The settings are in
[Environment Variables](../../../reference/environment-variables/#fleet-actuator--autoscaler).

### Stopping an agent

On `SIGTERM` (a scale-down, a roll, a node drain) an agent:

1. takes no new work: a packet that arrives is refused as stopping, and the
   task waits for another agent with no retry used;
2. lets running work finish and report, for up to its drain time
   (`CLOACINA_AGENT_DRAIN_SECONDS`, default 25 s);
3. kills the workers still running and hands their work back: the task is
   `Ready` again with the same attempt. Then it exits.

The pod's grace period must be longer than the drain time; the Kubernetes
default is 30 s. With `CLOACINA_AGENT_DRAIN_SECONDS` on the server, the actuator
gives agents that drain time and sets `terminationGracePeriodSeconds` to it
plus 15 s. An inline task and a poll run in the agent process and cannot be
handed back: the stale-claim sweep recovers them. The Docker actuator stops
a container with Docker's timeout (10 s).

## Poll triggers on agents

A server that runs no tenant code cannot call a poll trigger itself, so the
poll runs on an agent of the tenant. The interval, the target workflow and
`allow_concurrent` come from the package's metadata document.

1. **Due.** The tenant's scheduler takes a due poll with a compare-and-set on
   `last_poll_at`, so one replica sends each poll. A trigger whose last poll
   still runs skips that interval.
2. **Dispatch.** The server sends a poll packet to a live agent of the
   tenant, in pool `default`, with a free slot and the capability `job:poll`.
   A poll takes one slot while it runs.
3. **On the agent.** A worker loads the package, calls the trigger, and the
   agent answers fire (with the context) or skip.
4. **Fire.** The server starts the workflow as for a poll in process.

A poll is held like a task with no memory request, and to
`--fleet-poll-timeout-s` (default 30); the server waits that plus 10 seconds.
A poll with no answer (no agent, all full, no answer in time, a refusal, an
error) fires nothing; the reason is in the trigger's `last_poll_error`, and
the next interval polls again.

A poll uses a warm worker of its own kind, so a trigger's state in memory
lasts as long as that worker: at most `--warm-worker-max-jobs` polls, and
not across an idle gap longer than `--warm-worker-idle-seconds`. Keep state
that must last outside the process.

A tenant with a poll trigger keeps at least one agent in `default`, with an
actuator. With agents you start yourself, keep one running. Each poll is one
dispatch: a 10-second interval sends 360 packets an hour.

With `--single-trust` the server polls in its own process.

## Polling accumulators on agents

A Python polling accumulator (`@cloaca.polling_accumulator(interval=...)`)
calls its poll function at each interval and sends what it returns to its
reactor. On the server the function runs on an agent; the accumulator stays
on the server:

1. **Timer and owner.** The accumulator runs with its reactor, on the replica
   that owns the reactor. Its timer, its last-output checkpoint and the send
   to the reactor stay there.
2. **The poll.** At each interval the server sends a poll packet to a live
   agent of the tenant, in `default`, with the capability
   `job:accumulator_poll`.
3. **On the agent.** A worker imports the package and calls the function;
   the agent answers its JSON value, or no change for `None`. The limits are
   those of a poll trigger.
4. **On the server.** A value goes to the reactor and becomes the
   checkpoint.

One poll runs at a time: an interval that passes while a poll is out is
skipped, not queued. A poll with no answer emits nothing that interval. A
tenant with such an accumulator keeps at least one agent in `default`, as
for a poll trigger. Module globals last as long as the worker, as above.

With `--single-trust` the server calls the poll function in its own process.

## When to use what

| Situation | Use |
|---|---|
| One process, modest load, trusted code | The in-process executor (embedded, or the server with `--single-trust`). |
| More runners that may hold database access | [Several runners on one database](../horizontal-scaling/). |
| Tasks that must not reach the database, untrusted tenant code, or execution that grows apart from the server | The agent fleet. |

## Watching the fleet

The server's `/metrics` carry the fleet: `cloacina_fleet_agents_evicted_total`
(agents declared dead), `cloacina_fleet_work_reassigned_total` (work moved
off them), `cloacina_fleet_agent_sockets_unregistered` (per replica, the
agent sockets that the last sweeper tick closed because their agent had no
roster row), `cloacina_fleet_agent_sockets_closed_total` (per replica, all
the sockets the sweeper closed), `cloacina_delivery_outbox_open` (packets not yet acked), the
waiting-task gauges by pool, and the pool gauges. Agents expose no HTTP
endpoint: watch their logs and the server's metrics. See the
[Metrics Catalog](../../../reference/metrics-catalog/).

## See also

- [Deploy an agent fleet](../../../how-to/service/deploy-an-execution-agent-fleet/)
- [CLI Reference](../../../reference/cli/#agent): the agent's flags and the server's fleet flags.
- [Horizontal Scaling](../horizontal-scaling/)
- [Packages and the FFI Boundary](../../engine/packaging/)
