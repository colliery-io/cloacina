---
title: "The Agent Fleet"
description: "How cloacina-server sends tasks to cloacina-agent processes that hold no database connection: dispatch, results, failover, pools, placement, worker processes, scaling, polls and reactors"
sidebar:
  order: 45
---

The agent fleet moves task execution off the server onto `cloacina-agent`
processes. An agent holds no database connection. The server stays the only
process that writes the database; an agent fetches a package, runs a task
and reports the result.

The fleet is the server's default executor. Every task, poll and reactor
runs on an agent of its tenant, and the server loads packages from their
metadata only, so no tenant code runs in the server process (see
[Tenant code and the server process](../security-model/#tenant-code-and-the-server-process)).
The server runs tasks and reactors in its own process only with
`--single-trust` and `--default-executor default`. This keeps tenant code away from the server's
credentials, lets execution grow apart from the server, and lets tasks run
on machines that must not reach the database.

The flags and their defaults are in the
[CLI reference](../../../reference/cli/#agent) and
[Server Flags](../../../reference/server-flags/); the fleet metrics are in
the [Metrics Catalog](../../../reference/metrics-catalog/).

## The pieces

| Component | Role |
|---|---|
| `cloacina-server` | Claims a ready task, picks an agent, sends the work, writes the result. |
| `cloacina-agent` | Registers, fetches the package, runs the task in a worker process, reports the result. |
| `cloacina-compiler` | Builds and describes the packages the agents load. The server starts one for each build, as a Job or a container, and it ends after the build. |
| Delivery outbox | A table of work packets, each sent to its agent over the agent's delivery WebSocket and acked by the agent. |

## The fleet as C4 diagrams

These diagrams show the fleet in the [C4 model](https://c4model.com/). The
whole system is on the
[Architecture overview](../../engine/architecture-overview/#the-system): its
context and its containers. The diagrams here start at the containers of the
fleet and stop at the components.

### Containers

```mermaid
C4Container
    title Containers of the agent fleet

    System_Ext(kubernetes, "Kubernetes", "Runs the agents of each pool, and a Job for each package build.")

    System_Boundary(cloacina, "Cloacina") {
        Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
        Container(server, "cloacina-server", "Rust, axum", "The HTTP and WebSocket API, a runner for each tenant, and the fleet control loops.")
        ContainerDb(db, "Database", "PostgreSQL", "A schema for each tenant, and cloacina_global for keys, agents and the delivery outbox.")
    }

    Rel(server, kubernetes, "Applies a Deployment for each pool, starts a Job for each build", "Kubernetes API")
    Rel(agent, server, "Registers, gets work, fetches packages, reports results", "HTTP, WebSocket")
    Rel(server, db, "Reads and writes all state", "SQL")

    UpdateRelStyle(server, kubernetes, $offsetX="20", $offsetY="-60")
    UpdateRelStyle(agent, server, $offsetY="75")
    UpdateRelStyle(server, db, $offsetY="100")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

Each call between an agent and the server starts at the agent: the server
opens no connection to an agent. Kubernetes is there with the `kubernetes`
actuator only. With the `docker` actuator the server starts the same agents
as containers on a Docker daemon, and with `none` you start them.

### The server: how many agents run

```mermaid
C4Component
    title Components of fleet scaling in cloacina-server

    System_Ext(kubernetes, "Kubernetes", "Runs the agents of each pool, and a Job for each package build.")
    ContainerDb(db, "Database", "PostgreSQL", "A schema for each tenant, and cloacina_global for keys, agents and the delivery outbox.")

    Container_Boundary(server, "cloacina-server") {
        Component(kubernetes_actuator, "KubernetesActuator", "Rust, kube", "Makes the agents of each pool of a tenant match the agent count.")
        Component(fleet_control_loop, "fleet control loop", "Rust, tokio task", "Runs one tick on an interval, on the replica that holds the advisory lock.")
        Component(autoscaler, "autoscaler", "Rust", "Sets the agent count of each pool from the waiting tasks that do not fit.")
    }

    Rel(fleet_control_loop, autoscaler, "Calls step::run")
    Rel(fleet_control_loop, kubernetes_actuator, "Calls reconcile")
    Rel(autoscaler, db, "Reads the waiting tasks, writes the agent counts", "SQL")
    Rel(kubernetes_actuator, db, "Reads the pools, mints the agent key", "SQL")
    Rel(kubernetes_actuator, kubernetes, "Applies the Deployments", "Kubernetes API")

    UpdateRelStyle(fleet_control_loop, autoscaler, $offsetY="75")
    UpdateRelStyle(fleet_control_loop, kubernetes_actuator, $offsetY="75")
    UpdateRelStyle(autoscaler, db, $offsetX="55", $offsetY="-45")
    UpdateRelStyle(kubernetes_actuator, db, $offsetX="30", $offsetY="-45")
    UpdateRelStyle(kubernetes_actuator, kubernetes, $offsetX="-180", $offsetY="-10")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`KubernetesActuator` is one implementation of the trait `FleetActuator`.
`DockerActuator` and `NoopActuator` are the others, and `actuator::guard`
chooses one when the server starts. The fleet control loop does not run with
`NoopActuator`. The loop also reads the desired counts for the reconcile,
and it starts the package builds through the same actuator (see the next
diagram). See
[Pluggable actuators & substrate guard](#pluggable-actuators--substrate-guard)
and [Capacity limits & autoscaling](#capacity-limits--autoscaling).

### The server: how a package build starts

```mermaid
C4Component
    title Components of a package build in cloacina-server

    ContainerDb(db, "Database", "PostgreSQL", "Holds the build rows of each tenant in workflow_packages.")
    Container(compiler, "cloacina-compiler --build-id", "Rust, cargo, uv", "Builds one package, writes the result to its row, and ends.")
    System_Ext(kubernetes, "Kubernetes", "Runs the agents of each pool, and a Job for each package build.")

    Container_Boundary(server, "cloacina-server") {
        Component(fleet_control_loop, "fleet control loop", "Rust, tokio task", "Runs one tick on an interval, on the replica that holds the advisory lock.")
        Component(build_pass, "BuildPass", "Rust", "Claims a row for each free slot under the two caps, and ends the builds that ended.")
        Component(kube_builds, "KubeBuilds", "Rust, kube", "Makes, lists and deletes the build Jobs, their Secret and their NetworkPolicy.")
    }

    Rel(fleet_control_loop, build_pass, "Calls run")
    Rel(build_pass, db, "Reads the queues, claims rows, writes failures", "SQL")
    Rel(build_pass, kube_builds, "Lists, starts and deletes builds")
    Rel(kube_builds, kubernetes, "Creates, lists and deletes Jobs", "Kubernetes API")
    Rel(kubernetes, compiler, "Runs the pod of the Job")
    Rel(compiler, db, "Heartbeats the row, writes the result", "SQL")

    UpdateRelStyle(fleet_control_loop, build_pass, $offsetX="-25", $offsetY="75")
    UpdateRelStyle(build_pass, db, $offsetX="-150", $offsetY="-45")
    UpdateRelStyle(build_pass, kube_builds, $offsetX="-70", $offsetY="75")
    UpdateRelStyle(kube_builds, kubernetes, $offsetX="10", $offsetY="-30")
    UpdateRelStyle(kubernetes, compiler, $offsetX="-55", $offsetY="-50")
    UpdateRelStyle(compiler, db, $offsetX="-75", $offsetY="-62")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`BuildPass` calls `KubeBuilds` through the trait `FleetActuator`
(`list_builds`, `start_build`, `delete_build`). With the `docker` actuator,
`DockerBuilds` takes the place of `KubeBuilds` and starts one container for
each build. The diagram does not show the maintenance build
(`cloacina-compiler --maintenance`), which describes and checks the packages
of a tenant. It is a Job of the same kind, and it counts in the caps. The
rules of the pass are in
[Package builds](#package-builds).

### The server: which agent gets a task

```mermaid
C4Component
    title Components of task placement in cloacina-server

    Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
    ContainerDb(db, "Database", "PostgreSQL", "A schema for each tenant, and cloacina_global for keys, agents and the delivery outbox.")

    Container_Boundary(server, "cloacina-server") {
        Component(routes_agent, "routes::agent", "Rust, axum", "Serves the agent routes: register, heartbeat, result, keys and package fetch.")
        Component(agent_registry, "AgentRegistry", "Rust", "Keeps the roster of agents and selects an agent for a task.")
        Component(fleet_executor, "FleetExecutor", "Rust", "Places a ready task on an agent, sends the work packet and waits for the result.")
        Component(fleet_sweep, "fleet_sweep", "Rust", "Removes the agents with no heartbeat and moves their open work packets.")
    }

    Rel(agent, routes_agent, "Registers, sends heartbeats", "HTTP")
    Rel(routes_agent, agent_registry, "Calls register and record_heartbeat")
    Rel(agent_registry, db, "Reads and writes fleet_agents", "SQL")
    Rel(fleet_executor, agent_registry, "Calls live_agents and select_fleet_agent")
    Rel(fleet_executor, db, "Writes the placement and the work packet", "SQL")
    Rel(fleet_sweep, agent_registry, "Calls sweep_dead")

    UpdateRelStyle(agent, routes_agent, $offsetX="-165", $offsetY="-10")
    UpdateRelStyle(routes_agent, agent_registry, $offsetX="-40", $offsetY="-100")
    UpdateRelStyle(agent_registry, db, $offsetX="-180", $offsetY="-45")
    UpdateRelStyle(fleet_executor, agent_registry, $offsetY="75")
    UpdateRelStyle(fleet_executor, db, $offsetX="50", $offsetY="-45")
    UpdateRelStyle(fleet_sweep, agent_registry, $offsetX="-40", $offsetY="30")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

Each tenant has a `FleetExecutor` of its own, as the executor of the
tenant's runner. The placement is on the task row, in the schema of the
tenant, and the work packet is a row of the table `delivery_outbox`.
`fleet_sweep` also writes the database: it gives the open work packets of a
removed agent to a live agent. The rule of the selection is in
[How a task is placed](#how-a-task-is-placed).

### The server: how a work packet reaches the agent

```mermaid
C4Component
    title Components of work delivery in cloacina-server

    Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
    ContainerDb(db, "Database", "PostgreSQL", "A schema for each tenant, and cloacina_global for keys, agents and the delivery outbox.")

    Container_Boundary(server, "cloacina-server") {
        Component(routes_delivery_ws, "routes::delivery_ws", "Rust, axum", "Serves the delivery WebSocket of one recipient and applies its acks.")
        Component(ws_delivery_sink, "WsDeliverySink", "Rust", "Holds the open sockets of this replica, by recipient and tenant.")
        Component(delivery_relay, "DeliveryRelay", "Rust", "Gives each pending row of the outbox to the sink.")
    }

    Rel(agent, routes_delivery_ws, "Opens the socket, sends acks", "WebSocket")
    Rel(routes_delivery_ws, ws_delivery_sink, "Calls register")
    Rel(delivery_relay, ws_delivery_sink, "Calls deliver")
    Rel(routes_delivery_ws, db, "Marks a row acked", "SQL")
    Rel(delivery_relay, db, "Reads the pending rows, marks them delivered", "SQL")

    UpdateRelStyle(agent, routes_delivery_ws, $offsetX="-180", $offsetY="-10")
    UpdateRelStyle(routes_delivery_ws, ws_delivery_sink, $offsetY="75")
    UpdateRelStyle(delivery_relay, ws_delivery_sink, $offsetY="75")
    UpdateRelStyle(routes_delivery_ws, db, $offsetX="25", $offsetY="-45")
    UpdateRelStyle(delivery_relay, db, $offsetX="55", $offsetY="-45")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`DeliveryRelay` is a type of the `cloacina` crate, and each server replica
runs one. A relay whose sink has no socket for the recipient leaves the row
pending, and the relay of the replica that holds the socket sends it. The
sink puts a row on the channel of the socket, and `routes::delivery_ws`
writes it to the agent as a `push` frame. The same socket carries the
checkpoints and the reports of a reactor from the agent to the server.

### The server: how the result comes back

```mermaid
C4Component
    title Components of the result path in cloacina-server

    Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
    ContainerDb(db, "Database", "PostgreSQL", "A schema for each tenant, and cloacina_global for keys, agents and the delivery outbox.")

    Container_Boundary(server, "cloacina-server") {
        Component(routes_agent, "routes::agent", "Rust, axum", "Serves the agent routes: register, heartbeat, result, keys and package fetch.")
        Component(fleet_coordinator, "FleetCoordinator", "Rust", "Holds the waits for results and gives each report to its wait.")
        Component(fleet_executor, "FleetExecutor", "Rust", "Places a ready task on an agent, sends the work packet and waits for the result.")
    }

    Rel(agent, routes_agent, "Posts the result", "HTTP")
    Rel(routes_agent, fleet_coordinator, "Calls accept")
    Rel(fleet_executor, fleet_coordinator, "Calls register_pending")
    Rel(fleet_coordinator, db, "Stores a report for a different replica", "SQL")
    Rel(fleet_executor, db, "Writes the result of the task", "SQL")

    UpdateRelStyle(agent, routes_agent, $offsetX="-110", $offsetY="-10")
    UpdateRelStyle(routes_agent, fleet_coordinator, $offsetY="75")
    UpdateRelStyle(fleet_executor, fleet_coordinator, $offsetY="75")
    UpdateRelStyle(fleet_coordinator, db, $offsetX="-212", $offsetY="-45")
    UpdateRelStyle(fleet_executor, db, $offsetX="50", $offsetY="-45")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`FleetExecutor` registers the wait before it writes the work packet, and it
writes the result through the `TaskResultHandler` of the in-process
executor. A report for a wait of a different replica goes to the table
`fleet_result_inbox`; see
[A report can reach any server replica](#a-report-can-reach-any-server-replica).

### One agent

```mermaid
C4Component
    title Components of cloacina-agent

    Container(server, "cloacina-server", "Rust, axum", "The HTTP and WebSocket API, a runner for each tenant, and the fleet control loops.")

    Container_Boundary(agent, "cloacina-agent") {
        Component(connect_and_serve, "connect_and_serve", "Rust", "Registers the agent, sends its heartbeats and reads its delivery socket.")
        Component(spawn_packet_worker, "spawn_packet_worker", "Rust", "Fetches the package of a work packet, runs the packet and reports the result.")
        Component(warm_pool, "WarmPool", "Rust", "Keeps idle worker processes that have a package loaded.")
        Component(watchdog, "Watchdog", "Rust", "Reads the memory of each worker and stops a worker over its limit.")
        Component(worker, "worker", "Rust", "Gives a job to a worker process and holds it to its time limit.")
        Component(worker_main, "worker_main", "Rust, child process", "Loads the package and runs one task at a time.")
    }

    Rel(connect_and_serve, server, "Registers, opens the socket", "HTTP, WebSocket")
    Rel(spawn_packet_worker, server, "Fetches the package, posts the result", "HTTP")
    Rel(connect_and_serve, spawn_packet_worker, "Starts one for each work packet")
    Rel(spawn_packet_worker, worker, "Calls run_here_or_in_worker")
    Rel(worker, warm_pool, "Takes a warm worker, gives it back")
    Rel(worker, watchdog, "Calls watch")
    Rel(worker, worker_main, "Starts the process, writes the job", "stdin pipe")

    UpdateRelStyle(connect_and_serve, server, $offsetX="-170", $offsetY="-50")
    UpdateRelStyle(spawn_packet_worker, server, $offsetX="40", $offsetY="-45")
    UpdateRelStyle(connect_and_serve, spawn_packet_worker, $offsetY="75")
    UpdateRelStyle(spawn_packet_worker, worker, $offsetX="-170", $offsetY="-10")
    UpdateRelStyle(worker, warm_pool, $offsetX="40", $offsetY="-10")
    UpdateRelStyle(worker, watchdog, $offsetY="75")
    UpdateRelStyle(worker, worker_main, $offsetY="75")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`worker_main` is the agent binary started again as `cloacina-agent __worker`:
a process, not a part of the agent process. It writes its result on a pipe
that `worker` reads. A task marked `inline` runs in the agent process, with
no worker. The diagram shows the path of a task. A poll takes the same path
through `spawn_poll_worker`, and a reactor has a worker of its own; see
[Computation graph architecture](../../engine/architecture/). The module
`drain` stops the agent on `SIGTERM`, and the module `output` reads the
output of each worker. The limits of a worker are in
[Worker processes and limits](#worker-processes-and-limits).

## How a task reaches an agent

On the server:

1. **Claim.** The fleet executor claims the task with the same atomic claim
   as the in-process executor (see [Horizontal Scaling](../horizontal-scaling/#claims)),
   so one replica owns it.
2. **Pin the version.** An execution is pinned when it starts to the package
   version whose workflow made its task rows. Every task of the execution
   uses that version's artifact, dependencies, retry policy, time limit and
   placement, also when another version becomes active; if the pinned
   version is deleted, the task fails.
3. **Pick an agent.** A live agent of the task's tenant and pool, with a
   free slot, room for the task's requests, and an architecture that can run
   the build (see [How a task is placed](#how-a-task-is-placed)). An agent
   only ever gets work of its key's tenant. When no agent can take the task,
   the task stays `Ready`, keeps its attempt count, and is tried again after
   2 seconds: waiting for room never fails a task. A task that binds a
   secret waits the same way when the agent has no one-time secret key left
   (see [Secrets](../secrets/#delivery-to-the-fleet-per-execution-envelope-wrap)).
4. **Build the input** from the dependencies' outputs, with the same code as
   the in-process executor.
5. **Send.** It registers a wait for the result and writes a work packet to
   the outbox for the chosen agent. The replica that holds the agent's
   WebSocket pushes it.

On the agent:

6. **Check the architecture.** The agent refuses a packet built for another
   target triple than its own.
7. **Fetch** the package by digest, once per digest. A failed fetch puts the
   task back to `Ready` with its attempt count, for up to
   `--fleet-artifact-fetch-wait-s` per attempt; past that the attempt fails.
8. **Run and report.** It runs the task in a
   [worker process](#worker-processes-and-limits) and posts the result,
   again with a backoff after a passing failure (no connection, a time
   limit, `5xx`, `408`, `429`) until the server's wait is over. The agent
   acks the packet only after the result is delivered or the wait is over,
   so an open outbox row means work in flight.

The server hands the result to the in-process executor's result handler, so
state writes, retries and stored outputs are the same wherever the task ran.

### A report can reach any server replica

The wait for a result is in the memory of the dispatching replica, but the
agent posts to the service address. A replica with no wait for the result
stores it in the `fleet_result_inbox` table; a Postgres notice tells the
replica that waits, which takes the row with a delete (and reads the inbox
every 5 seconds in case a notice is lost). A report that cannot be stored
gets `5xx`, and the agent sends it again. A stored report resolves only its
own dispatch, and one that no replica waits for is deleted after about 15
minutes.

### A replica that stops: another one takes over the wait

A restart or a rolling upgrade stops the replica that waits, while the agent
keeps running the task. So the executor also records the dispatch
(`dispatch_id` and outbox row) on the task row. Every 15 seconds each fleet
executor looks for rows of its tenant with a recorded dispatch and a claim
heartbeat older than 60 seconds:

- **The packet is not acked, or its report is stored.** The executor takes
  the claim (a compare-and-set) and waits in place of the stopped replica.
  The task finishes once, on its first dispatch.
- **The packet is acked and no report is stored.** No report will come: an
  agent stores its report before it acks. The executor clears the record and
  the stale-claim sweep makes the task `Ready`. It runs again, once.

A takeover comes 60 to 75 seconds after the replica stops. A replica that
stops between writing the packet and recording the dispatch leaves no
record; that task can run twice.

A replica does not take over a dispatch it still waits for itself: it
renews the claim heartbeat. A claim is released only by the runner that
holds it, so a replica whose wait was taken over does not clear the claim
of the replica that took it.

**After a database outage** the claim heartbeat of every dispatch in flight
is old, because none could be written. So each replica holds its takeovers:
once the database is back, it takes over nothing for 60 seconds, and the
replica that still waits renews its claim heartbeat in that time. A database
error during the hold starts it again. The cost: a dispatch whose replica
stopped during the outage is taken over 60 seconds later. A replica that
starts after the database is back saw no outage and takes over as usual.

### A packet the agent cannot decode

A packet the agent cannot read (the server and the agent are of different
versions) gives it no task id. The agent sends
`POST /v1/agent/undecodable` with the outbox row id and its error. The
server ends the wait with a failure that names the agent, both versions and
the error, and the task's retry policy decides what follows.

### Who may act as an agent

Which agent, dispatch and outbox row a key may touch is decided by
ownership, in one module (`cloacina::security::ownership`) that the agent
routes, the result path and the delivery WebSocket all call. An agent row's
owner is the tenant and the API key that registered it.

- **Register.** With no `agent_id` the server assigns one. An id that
  another tenant or key holds is refused (`409 agent_id_taken`); its own key
  may register it again, as an agent does when it reconnects.
- **Heartbeat, result, key top-up, delivery socket.** Only from the key that
  holds the agent (`404 agent_not_registered`, `403 agent_access_denied`).
  A platform admin key gets no bypass. A key that the agent renewed counts as
  the key that it registered with.
- **Result.** It counts only from the agent the packet is addressed to (a
  moved packet is addressed to the new agent), in the packet's tenant, with
  the packet's `dispatch_id`. A report stored for another replica carries
  its sender, and gets the same check.
- **Delivery.** An `ack` applies only to an outbox row of the connection's
  own recipient and tenant.
- **Rows from before the owner existed.** A key of the row's tenant may
  heartbeat, report and top up for it; nobody may open its `agent:<id>`
  socket. The agent's next register makes its key the owner.

Agents that share one key are one owner and can act as each other. The
Kubernetes actuator gives every agent of a tenant the same key; agents that
must be separate need separate keys.

## Multi-architecture dispatch

A Rust package is native code and runs only on the architecture it was
built for. So it can have a primary build in `workflow_packages` and one
row per extra target triple in `package_artifacts`. The compiler records
the primary's triple in the metadata document (`target_triple`); a package
built before that record is taken to be of the server's own triple. Agent
selection keeps only agents of those triples, and the packet carries the
build for the chosen agent's triple. A Python package runs from source on
any agent, unless it vendors native wheels: then only on their platforms.

## Liveness and dead-agent reclaim

Agents send a heartbeat on the interval the server gives them. After
`--agent-liveness-misses` missed beats (about 45 s by default) the server
marks the agent dead and moves every outbox row addressed to it and not
acked to a live agent of the same tenant. With no live agent the rows stay,
and the executor's wait drives a retry. The moved packet keeps its task and
`dispatch_id`, so the wait gets the new agent's result. A removed agent's
later result is refused.

A live agent keeps its packets: each heartbeat names the packets it works
on, and the server renews them. A packet that arrives twice starts no
second run.

**After a database outage** every agent's last heartbeat is old. So the
first sweep that reads the database again starts a hold of one liveness
window, per replica: no agent is evicted and no work is moved until it
ends, and live agents send heartbeats in it. The cost: an agent that died
during the outage is removed one window later.

**An evicted agent that is alive** (a replica that started after the outage
holds nothing and can evict it) gets no work, even with its socket open. Its
next heartbeat gets `404 agent_not_registered`; it then closes its socket
and registers again under the same id, and its tasks in flight report under
that id. Each sweeper tick also closes the socket of each agent with no
roster row.

## Time limits and retries

- **The time limit is per task**: `timeout_seconds` on the task, else
  `--fleet-task-timeout-s`, never more than `--fleet-task-timeout-max-s`
  (with a warning).
- **The agent enforces it.** The clock starts when the worker has loaded the
  package (a load longer than 20 seconds comes off the limit). At the limit
  the worker drops the call of a Rust task, and the task stops at its next
  `.await`. The worker waits 1 second. If the task stopped, the worker
  reports a timeout and stays warm. If not, the agent ends the worker. At
  the limit plus 3 seconds, the agent kills a worker that has not reported,
  and every process the task started, and reports a timeout. The server waits for the limit plus 30 seconds, then
  sends the agent a cancel.
- **A result the agent still holds is waited for.** If the agent still holds
  the packet after the cancel (its row is not acked and its heartbeat
  renewed it in the last 60 seconds, or the read fails), the server waits up
  to 15 minutes more. A result the agent could not deliver while the server
  or its database was away is then taken as if it had come in time.
- **The retry policy is the task's own.** A failure arrives as
  `agent failure (<class>): <the task's error>`, so a retry condition reads
  what the task wrote.

What recovery means:

- **It is failover, not checkpointing.** A task that runs again starts from
  the beginning.
- **Two copies can be alive at once.** When an agent is declared dead, or
  the dispatching server stops, no cancel is sent: the first agent, if it
  lives, runs the task to its time limit. A task that writes outside its
  context must be safe to run twice, also at the same time. A task marked
  `inline` is never stopped.
- **A late report changes nothing.** It counts only for its own dispatch,
  and only while the dispatching server holds the claim.
- **Detection time** is about `heartbeat interval × misses`.

## Pluggable actuators & substrate guard

The server can run a tenant's agents for it. The control loop decides how
many agents each pool should have; an actuator makes it so:

| Actuator (`CLOACINA_FLEET_ACTUATOR`) | What it does |
|---|---|
| `none` (default) | Nothing: you run agents yourself. |
| `docker` | Starts and stops labelled agent containers on the Docker daemon that `DOCKER_HOST` names (default: the local one). For one user only: no namespaces, no network policy. |
| `kubernetes` | Runs one agent Deployment per pool in the tenant's namespace, `cloacina-tenant-<t>`, with a NetworkPolicy and hardened pods. |

The actuator is checked at start and fails closed: `docker` refuses to start
inside Kubernetes, with no Docker socket, or with a `DOCKER_HOST` that does
not work, `kubernetes` refuses outside a
cluster. A wrong actuator stops the server instead of scaling the wrong
thing.

Each actuator mints a key of role `agent` for the tenant. Docker gives each
container its own key and revokes it when the container stops. Kubernetes
keeps one key per tenant in a Secret, for the pods that start, and rotates it
before it expires (see [Key expiry](../security-model/#key-expiry)). Keys the
actuator mints are named `agent:<tenant>:<uuid>`; do not give that prefix to a
key of your own. Every list, start and scale is scoped to one tenant of one
deployment: the label `cloacina.deployment` on a Docker container or a tenant
namespace names the database of the server that owns it.

A rotation does not stop a running agent or its tasks. The heartbeat answer
asks the agent to renew its key, and the agent gets one of its own from
`POST /v1/agent/key`. It keeps the new key in memory only and uses it from the
next request on, also to report a task that started before. The old key stays
valid until it expires.

The pods of a pool roll for a key, and drain first (see
[Stopping an agent](#stopping-an-agent)), only when:

- a person revoked the key that the pods started with. That revoke also
  revokes the keys renewed from it;
- the key expired before the actuator replaced it;
- an agent of the pool is of a release that cannot renew its key.

When a person revokes the renewed key of one agent, that agent takes no new
work, lets running work end, and exits. Its container starts again with the
key of the Secret.

The tenant's NetworkPolicy is a second line: the server's own checks are
the tenant boundary. An agent has no health endpoint, so the pods have no
probes; the server tracks liveness by heartbeat. The pod settings are in
[Deploying to Kubernetes](../../../how-to/service/deploying-to-kubernetes/);
what a task can reach in a pod is in the
[Security Model](../security-model/#what-a-task-can-reach-on-its-agent).

## Agent pools

A tenant's managed agents are in pools. A pool is a set of agents of one
size: CPU and memory requests and limits, slot count, image, service account
and extra egress rules. On Kubernetes each pool is a Deployment, and a
change of its settings rolls it. Every tenant has a pool `default`, bounded
by the tenant's agent limit; a platform admin adds and sizes others through
the [pool API](../../../reference/http-api/#agent-pools) (see also
[Give a pool a cloud identity](../../../how-to/service/deploy-an-execution-agent-fleet/#give-a-pool-a-cloud-identity)).

An agent gives its pool when it registers; with none it is in `default`. A
task names its pool with `pool = "large"` on
[`#[task]`](../../../reference/macros/#pool-and-requests) or
[`@task`](../../../reference/python-api/task/#pool-and-requests), else runs
in `default`. A task runs only on agents of its pool. It never moves to
another pool because its own is full: it waits.

### How a task is placed

A task may request CPU and memory (`cpu = "4"`, `memory = "32Gi"`). An agent
reports its CPU, memory and slot count (`max_concurrency`) when it
registers, less a reserve for itself (`--reserved-memory`). The server
records on the task rows the tasks placed on each agent and not yet
reported, so every replica sees the same sum. A task with a request counts
its request; a task with none counts one slot's share of the agent; on an
agent that reports no totals, tasks count by slots only.

**The rule.** A task can go to an agent that is live, of its tenant and pool,
can run the package, has a free slot (the slot count caps the agent whatever
the requests say), and has free CPU and memory for the task. Of those, the
server picks the agent with the least free memory, so agents with the most
room stay free for large tasks; between equals, the one with most free
slots.

**Two replicas and the last free room.** Each replica writes its placement
on the task row, then reads the agent's sum again. If the sum is over what
the agent holds, it takes its placement back and its task waits. So an agent
never gets two tasks on the same room.

**A memory request is also the task's limit.** Set it to the task's peak. A
CPU request decides placement only; it caps nothing. A reactor names no
pool and requests nothing: it goes to an agent of `default` and holds one
slot.

### Worker processes and limits

An agent runs each task in a worker process: the agent binary started again
as a worker. The agent fetches the package and unwraps the task's secrets;
the worker loads the package, runs the task and hands the result back over a
pipe. The work packet, the secrets and the package paths go in on the
worker's stdin, never in its arguments or environment. The worker has no API
key and makes no request to the server. It has its own `TMPDIR`, emptied
after each task. Its output goes to the agent's log, with the task's ids.

A task's memory limit is its memory request, else what the agent offers
divided by `max_concurrency`; with neither, there is no limit.

| Enforced | How |
|---|---|
| Memory of one task | Every 250 ms the agent reads the memory of each worker and its processes (on Linux `RssAnon` + `RssShmem`) and kills a worker over its limit: `task exceeded its memory limit of <limit>`. |
| Memory of the agent | Above 80% it ends its largest idle warm worker; above 95% an idle one if any, else its largest worker (`the agent ran out of memory`). |
| The kernel's OOM kill | Each worker sets `oom_score_adj` to 1000, so the kernel picks a worker, not the agent, where the kubelet kills one process (see below). |
| Time, a cancel | The agent kills the worker. |
| Address space, files, processes, CPU time | `setrlimit` on the worker (Linux), as a backstop. |
| A crash | It ends the worker only: `the task's worker process ended with no result`. |

A kill is a `SIGKILL` to the worker's process group: the task cannot clean
up.

The limit counts the package load. A new worker loads the package after the
agent starts to read its memory, before the task starts. For a Rust package,
the worker copies the library file from the agent's cache and maps the copy;
it does not read the library into memory. On Linux the load adds less than
1 MiB to the worker's memory, for a library of any size (measured with
libraries of 1.7 MiB to 350 MiB). A worker stopped over its limit before its
task started fails with `task exceeded its memory limit of <limit> while
loading the package`. A warm worker has its package loaded already.

Not enforced:

- **CPU.** Tasks of one agent share its CPU. Workers run at `nice` 5, so the
  agent's heartbeat keeps going.
- **Memory between two reads.** A task that grows faster than 250 ms can
  reach the pod's limit first. With cgroup v2 on Kubernetes 1.28 or later
  the kubelet's default is a group kill: the kernel kills every process of
  the container, the agent too. A kubelet with `singleProcessOOMKill: true`
  (Kubernetes 1.32 or later) kills one process, a worker by its OOM score:
  the task fails with `the agent ran out of memory: the kernel killed the
  task's worker`, and the agent goes on. The kernel needs some milliseconds
  to free the memory of the killed worker. When the agent asks for memory in
  that time, the kernel can kill the agent too. Its container then starts
  again, and the server runs the tasks of the agent again, with the same
  attempt number.
- **Mapped files** are not counted; memory shared after a `fork` is counted
  for each process.
- **A cgroup per worker.** A restricted pod has a read-only cgroup
  filesystem.
- **A process that leaves the process group** is not killed with the worker.
- **Outside Linux** there is no `setrlimit` and no OOM score.

**An inline task** (`inline = true`) runs in the agent process. It saves a
process start and, for Python, an interpreter start and an import. It gives
up the memory limit, the kill (at its limit the agent frees the slot, but
the body runs on) and the separation (a crash takes the agent down). Its
requests still count for placement. Use it for short, small, frequent tasks.

#### Warm workers

Loading the package is most of what a task in a worker costs. So after a
task the worker waits, package loaded, for the next work of the same kind
(task or poll), package digest, tenant and memory limit. A
warm worker never runs work of another tenant, package or version.

| Shared between two tasks of one warm worker | Not shared |
|---|---|
| The loaded package: statics, module-level state (a cache, a client, a global). | Files in `TMPDIR`: checked and cleared after each task. |
| Threads a task left running. | The environment: a task that changes it ends its worker. |
| Files written outside `TMPDIR`. | Processes: a task that leaves one ends its worker. |
| Memory left allocated: it counts for the next task's limit. | Secrets: each task gets only its own. |

A warm worker also ends when it is idle too long, after a number of runs (a
replacement loads first), when it holds too much of its limit after a task,
when its task was killed, when the agent has too many idle workers, or when
the agent is above 80% of its memory. The `--warm-worker*` flags set these
bounds; `--warm-workers 0` turns warm workers off. Idle warm workers hold no
slot, but their memory counts for the agent.

A pool sets the idle time of its agents' warm workers with
`warm_worker_idle_seconds` (1 to 86400). With no value, the agent's
`--warm-worker-idle-seconds` applies (60 s). A longer idle time helps a
package that is slow to load and runs every few minutes. A Python task that
imports pandas, pyarrow and duckdb took about 10.5 s on a new worker and
2 ms on a warm worker. A longer idle time also keeps memory: one idle worker
of that package held 78 MiB. The 80% check above still ends idle workers
when the agent is short of memory.

#### Reactors

A reactor has a worker of its own, which is not a warm worker: it runs for as
long as its agent owns the reactor, and holds one slot of the agent for that
time. It has no time limit and no CPU limit. Its memory limit is what the
agent offers divided by `max_concurrency`, and the agent kills a worker over
it as it kills a task's worker. See [Reactors on agents](#reactors-on-agents).

### Which waiting task gets the room that frees

The waiting tasks of a tenant are dispatched in [priority](../../priority/)
order, so free room goes to the first task that fits. While a task with a
better priority is put off, worse tasks of its pool wait until they have
aged level with it. Tasks of the same priority never hold each other back: a
small task still passes a large one that waits for room.

### What a publish checks

When the tenant's runner loads a package, it checks each task against the
tenant's pools. The package is refused when a task names a pool the tenant
does not have, or requests more CPU or memory than one agent of its pool can
hold. A refused package gets build status `failed`, with a build error that
names the task, the pool and the numbers. A pool for agents you start by
hand needs a row too: create it with `max_agents` 0, so the server starts no
agents for it.

## Capacity limits & autoscaling

Two numbers bound a tenant's pool `default`: the **agent limit**, a platform
default (`CLOACINA_DEFAULT_MAX_AGENTS`) or a value a platform admin sets,
which a tenant cannot raise; and **`desired_count`**, the target in
`[0, limit]`, which a tenant moves by one through the
[fleet API](../../../reference/http-api/#tenant-agent-fleet) and the
autoscaler moves in `[CLOACINA_AUTOSCALE_FLOOR, limit]`. Each other pool has
its own `min_agents` and `max_agents`, set by a platform admin. The same
loop then makes the actual count match through the actuator;
`CLOACINA_AUTOSCALE=false` stops automatic scaling but keeps that
reconcile.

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
4. **Down**: a pool with nothing in flight and nothing waiting for the idle
   time, and no scale-down in the last cooldown, goes back to its min.
5. **Step down**: a pool with work but an idle agent and nothing waiting
   loses one agent after the idle time, then one per cooldown, down to its
   min.

The work is read again just before a scale-down is written. Idle agents go
first: on Kubernetes the actuator sets
`controller.kubernetes.io/pod-deletion-cost` on the pods; on Docker it stops
the idle agents' containers by id.

| Pool | min | max |
|---|---|---|
| `default` | `CLOACINA_AUTOSCALE_FLOOR` (0); at least 1 for a tenant with a poll trigger or a reactor | the tenant's agent limit |
| another pool | its `min_agents`, else its `max_agents` | its `max_agents` |

- **Scale to zero.** A pool with min 0 has no agent until work comes: the
  first run comes one tick plus an agent start later.
- **A task larger than one agent** of its pool does not scale the pool.
- **A pool at its max** writes the reason on the waiting tasks'
  `wait_reason`: `pool_at_max`, or `tenant_agent_limit` for `default`.

The pool state is in the database, with the database clock, and one replica
leads each tick through a Postgres advisory lock, so two replicas never
scale one tenant at once. The settings are in
[Environment Variables](../../../reference/environment-variables/#fleet-actuator--autoscaler).

Each step of a tick, for example the reconcile of one tenant, has a limit of
5 minutes, and an answer of the Kubernetes API has 60 s. When a step gets no
answer, the server logs `a step got no answer in its limit` with the step and
the tenant, and the tick goes on with the next tenant. The next tick starts
the step again, after the other tenants. When 3 tenants in a row get no
answer, for example while the Kubernetes API is down, that part of the tick
ends. Then the lock is free soon, and the next tick starts with the other
tenants. When the server cannot read if a tenant has poll triggers or
reactors, the tick changes no agent of that tenant. A replica that does not get the lock
for 10 minutes logs the database session that holds it.

### Stopping an agent

On `SIGTERM` (a scale-down, a roll, a node drain) an agent:

1. takes no new work: a packet that arrives is refused as stopping, and the
   task waits for another agent with no retry used;
2. lets running work finish and report, for up to its drain time
   (`CLOACINA_AGENT_DRAIN_SECONDS`);
3. kills the workers still running and hands their work back: the task is
   `Ready` again with the same attempt. Then it exits.

The pod's grace period must be longer than the drain time; the actuator sets
`terminationGracePeriodSeconds` to the drain time plus 15 s. An inline task
and a poll run in the agent process and cannot be handed back: the
stale-claim sweep recovers them. A reactor's worker is stopped, and the
server gives the reactor to another agent when this one is gone. The Docker
actuator stops a container with Docker's timeout (10 s).

## Package builds

With an actuator and `CLOACINA_TENANT_COMPILERS=true`, the server builds the
packages of each tenant. A build is a Kubernetes Job (or a Docker container)
that runs `cloacina-compiler --build-id <package id>`, builds one package,
writes the result to its row and ends. No compiler runs between builds.

At each tick, the fleet loop runs the build pass, on the replica that holds
the fleet lock. So the caps have one writer, and need no lock of their own.
The pass:

1. Lists the live builds of all tenants in one call.
2. Ends each build that ended. If its row is still `building`, the build
   wrote no result. After an OOM or the deadline, the row gets `failed` with
   the reason, for example
   `the build Job failed: OOMKilled (exit 137), memory limit 6Gi`. After
   another end, for example a pod lost to a node restart, the row goes back
   to `pending` and builds again, at most 2 times. Then the pass deletes the
   Job.
3. Sets a `building` row with no build back to `pending`. This occurs after
   a start that failed, a Job that someone deleted, or an upgrade.
4. Starts builds for the `pending` rows, the oldest row first, one tenant
   after the other. A tenant has at most 4 live builds. The cluster has at
   most `CLOACINA_TENANT_COMPILER_MAX_BUILDS` (default 16).
5. For each start, claims the row (`building`) first, then starts its Job.

The caps count live Jobs, not `building` rows. A tenant with packages to
describe or to check gets one maintenance build
(`cloacina-compiler --maintenance`), and it counts in the caps. A package
whose maintenance fetch failed waits for its next try, and is not to check
until then: a source that stays down does not start a maintenance build at
each tick.

A Job has `backoffLimit: 0`. Its `podFailurePolicy` fails the Job on a
non-zero exit, and does not count a pod that a node drain or an eviction
stopped: Kubernetes makes a new pod. The deadline of the Job
(`activeDeadlineSeconds`) is the build timeout and 420 s.

The server, not Kubernetes, builds a package again (CLOACINA-T-1591). The
compiler's result (exit 3), an OOM and the deadline are final: a new build of
the same package ends the same way. A build that ended with no result on its
row, for example `Unknown (exit 255)` after a k3s restart, builds again, at
most 2 times. Then the row ends `failed` with
`the build Job failed: <reason> (retried 2 times)`. The leader keeps the count
in memory, so a new leader starts it again. The Docker actuator has the same
rule. A failed package stays `failed` until the next publish.

A Job connects to the database as the build role of its tenant
(`<tenant>$build$<database>`), with the URL in the Secret `cloacina-compiler-db`. The
server sets a new password only when the tenant has no live build, so a Job
that runs keeps a password that works.

At its first tick as leader, a server deletes the compiler Deployment
`cloacina-compiler` that an older server made in each tenant namespace, one
time for each start. With Docker, it removes each compiler container of its
own database with no `cloacina.build-id` label. A build that ran in it goes back to `pending`, and
builds again as a Job.

For the settings, the cache and the way to read a failed build, see
[Compilers the server makes](../../../how-to/service/running-the-compiler/#compilers-the-server-makes).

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
`--fleet-poll-timeout-s` (30 s); the server waits that plus 10 seconds. A
trigger with its own `poll_timeout` uses that limit in place of
`--fleet-poll-timeout-s`, up to 24 hours. A provider member trigger has 60 s
by default. A long poll keeps its slot of the agent. A poll with
no answer (no agent, all full, no answer in time, a refusal, an error) fires
nothing; the reason is in the trigger's `last_poll_error`, and the next
interval polls again.

A poll uses a warm worker of its own kind, so a trigger's state in memory
lasts only as long as that worker. Keep state that must last in the
trigger's cursor: the packet carries the stored cursor (`cursor`), and the
answer of the agent carries the next one (the key `"cursor"` of the answer).
The server saves it on the schedule row. An agent of an earlier release
ignores the cursor; the server then keeps the stored value. See
[Keep a Trigger Cursor](../../../how-to/workflows/keep-a-trigger-cursor/). A tenant with a poll trigger keeps at least one agent in `default`
with an actuator; with agents you start yourself, keep one running. Each
poll is one dispatch: a 10-second interval sends 360 packets an hour.

An agent of the wrong platform runs no polls. While no agent in `default` is
of a platform with a build of the package, the autoscaler keeps one agent more,
when the agent limit of the tenant permits it. When an agent that can run the
polls registers, that agent stays and the idle agent goes.

With `--single-trust` the server polls in its own process.

## Reactors on agents

A server that runs no tenant code runs no reactor. Each reactor of a tenant,
its accumulators and the graphs bound to it run in one long-lived worker
process on an agent of the tenant: the graph runner. Nothing of a reactor
loads in the server, so a package with a native stream provider, a native
reactor member, a Python stream accumulator or a Rust polling accumulator
loads on a server like any other.

The server accepts each of these kinds of reactive code. The end-to-end
tests of the graph runner run each kind in a worker on an agent:

| Kind | What runs in the worker |
|---|---|
| A reactor and its graph, from a Rust or a Python package | The firing criteria and the graph |
| An accumulator that takes injected events | The accumulator function |
| A stream accumulator of a Rust package on a native provider | The source of the provider, for example a Kafka consumer |
| A stream accumulator of a Python package on a native provider | The source of the provider |
| A polling accumulator of a Python package | The poll function, on its interval |
| A polling accumulator of a Rust package | The poll function, on its interval, through the plugin interface of the package |
| A reactor with a member of a native provider | The member, which makes the decision to fire |

For the last four kinds, the tests also read the log of the server: the
server runs none of this code. On Linux they read the process maps of the
server, which do not have the provider library.

### Owner and epoch

The server keeps one row per reactor in the global table
`reactor_assignments`: the owner agent and an epoch. The table holds no
checkpoint.

1. **Place.** A reactor that can run and has no live owner goes to a live
   agent of the tenant, in pool `default`, with a free slot and the
   capability `job:reactor`. An agent of this release registers the
   capability on Unix. The agent must load the plugin interface of each
   package of the reactor, and each package must have a build for its
   platform. Tasks and polls have the same check. One update with a compare on the epoch sets the owner
   and raises the epoch, so of several replicas one places the reactor.
2. **Start.** The server sends the agent a start packet: the packages that
   take part, the epoch, the last stored checkpoint and the
   [size limits](#size-limits). The packet stays open while the reactor runs,
   and the agent's heartbeat renews it.
3. **Run.** The agent starts one worker for the reactor. The worker loads the
   packages as a daemon loads them and keeps the state in memory. A
   `{{ VAR }}` in an accumulator's config resolves in the worker, from
   `CLOACINA_VAR_<NAME>` in the agent's environment.
4. **Stop.** A reactor whose declaration changed starts again on its agent.
   When the agent cannot run the new version, the old version runs until an
   agent can take the new one.
   A reactor that no loaded package declares is stopped: the server sends a
   cancel, and the agent ends the worker, acks the start and frees the slot.

A package can declare a reactor and no graph, in Rust and in Python. The
reactor runs in the same way, and each firing starts the workflows that
subscribe to it.

A reactor needs a live agent of its tenant. With none it has no owner:
`GET /v1/health/reactors` shows it as `unassigned`, with the cause in
`wait_reason`, and the events injected
into its accumulators and its manual fires wait in the outbox. They run when
an agent takes the reactor. With an actuator, the fleet loop keeps one agent
in `default` for a tenant with a reactor that can run; with agents you start
yourself, keep one running. An agent of the wrong platform does not count.
While the reactor waits for a platform, the autoscaler keeps one agent more,
when the agent limit of the tenant permits it. When an agent takes the reactor,
the idle agent goes.

### Checkpoints

After a write of its state the worker hands all of it to its agent as one
checkpoint: the reactor's cache and queue and each accumulator's state, at
most one every 500 ms. The agent sends it on its delivery WebSocket, with
the firings since the checkpoint before. The server stores a checkpoint only
from the owner at the current epoch, and writes the firings with it. It
refuses a checkpoint of an older epoch, and the agent that sent it stops the
reactor. A checkpoint with no answer is sent again, with the newest state.

A checkpoint is tenant data. The server stores it in the table
`reactor_checkpoints` of the tenant's schema, through the tenant's pool and
Postgres role, one row per reactor. The firings go to the same schema. A
delete of the tenant drops the schema, and the checkpoints go with it.

The owner and the checkpoint are in two schemas, so the server makes two
compares. It reads the owner and the epoch in `reactor_assignments` first.
Then the statement that writes the checkpoint compares the epoch of the
checkpoint row: it writes only when that epoch is not above the epoch of the
checkpoint. Before the server sends a start, it raises the epoch of the
checkpoint row to the epoch of the start and then reads the checkpoint. So
after the start of a new owner, a checkpoint of the owner before is not
stored, and the new owner starts from each checkpoint that was stored.

An injected event is a packet for the owner agent. The agent acks it only
after the server has stored a checkpoint that covers it. An event that is
not covered goes to the worker again after a restart, and to the next owner
after a failover. So an event is not lost, and a firing can run twice.
The worker hands each event to its accumulator in order and waits when the
accumulator's channel is full, so a burst of events is not cut short.

### Failover

| What stops | What follows |
|---|---|
| The worker | Its agent starts it again from the last checkpoint after 1 second. The wait doubles with each restart, up to 30 seconds, and goes back to 1 second after a run of 60 seconds. When the worker did not load the reactor, the wait grows up to 5 minutes. Until a new worker runs, the reactor shows as `failed` with the reason. The owner and the epoch stay. |
| The agent | The dead-agent sweep finds the owner dead after `--agent-liveness-misses` missed beats (about 45 s by default) and closes its start. The server gives the reactor to another live agent with a new epoch, and the new worker starts from the last stored checkpoint. |
| The server | The agents connect again. Each reactor keeps its owner and its epoch, and the checkpoints with no answer are sent again. |

After a restart a `latest` reactor fires once with the values it restored. A
`sequential` reactor keeps its queue in the checkpoint and goes on from it.

### The reactor API

The server answers the reactor routes from what the owner agent reports: the
health, the counters, the last fires and the state. Every 2 seconds the
worker looks at its report; the agent sends it on its delivery WebSocket when
it changed, and at least every 30 seconds. The server stores the last one of
the owner. So any replica answers `GET /v1/health/reactors`,
`/v1/health/graphs`, `/v1/health/accumulators` and the fires of a reactor.

Each row of `GET /v1/health/reactors` names the owner agent
(`owner_agent_id`), the epoch (`epoch`) and the time of the last report
(`reported_at`). The server takes them from the reactor's row, not from the
report. A report older than 90 seconds, which is three of the 30 second
intervals, is stale: the health of the reactor, of its graphs and of its
accumulators is then `stale`, with the health of the last report in `last`.
This is the mark of an owner that lives and whose worker does not report. A
dead owner loses the reactor to the dead-agent sweep first, and the reactor
then shows `unassigned`. When the server gives a reactor to an agent, it
drops the report of the owner before.

A manual fire, a pause, a resume and an injected event are packets for the
owner agent, from the REST routes and from the reactor and accumulator
WebSockets. The answer to a fire, a pause or a resume says that the command
is sent. A reactor shows `starting` from its placement to its owner's first
report. When the owner cannot run the reactor, it reports the reason, and the
reactor shows `failed`.

### Size limits

A reactor reacts to small pushed values. Pass large data as a pointer (a key
or a URL), as with a task context. Each reactor has four size limits, with
the same defaults wherever it runs. `0` turns a limit off.

- **On an agent.** The server sends the limits of its four flags in the
  start packet, and the worker applies them.
- **In the server process** (`--single-trust`). The server applies the limits
  of the same four flags.
- **In embedded use.** A `ComputationGraphScheduler` starts with the
  defaults. Change them with `with_limits(ReactorLimits { .. })`, or start
  the graph with `EmbeddedGraph::spawn_with_limits`. The fields are
  `value_max_bytes`, `checkpoint_warn_bytes`, `checkpoint_max_bytes` and
  `queue_max_bytes`.

| Limit | Flag | Default | Over the limit |
|---|---|---|---|
| One value | `--reactor-value-max-bytes` | 8 KiB | An event injected over REST is refused with `413 accumulator_event_too_large`. An event from a WebSocket or a stream source is dropped, counted and logged, and the stream goes on. A value that an accumulator emits is not sent to the reactor. |
| Checkpoint warning | `--reactor-checkpoint-warn-bytes` | 64 KiB | The checkpoint is logged and counted, and still stored. |
| Checkpoint maximum | `--reactor-checkpoint-max-bytes` | 256 KiB | The checkpoint is not sent. The reactor keeps running and shows `degraded` with `checkpoint_over_max`: the bytes, the maximum and the largest accumulators. Nothing after its last stored checkpoint is durable, and its injected events are not acked until a checkpoint fits. |
| Queue of a `sequential` reactor | `--reactor-queue-max-bytes` | 1 MiB | The reactor takes no new value until the queue is shorter. Nothing is dropped. |

The checkpoint sizes do not count the queue of a `sequential` reactor.

A reactor in the server process, or an embedded reactor with a database, has
no checkpoint: its state is rows of the database. The two checkpoint sizes
then apply to the bytes of those rows together: the reactor's row and the
rows of each accumulator. Over the maximum, the write that goes over is
refused with an error that names the setting, and no row of the reactor is
written until the state fits again; then the rows that were refused are
written. On a server, the reactor shows `degraded` with `checkpoint_over_max`
until the state fits again, as a reactor on an agent does. The database keeps the reactor's cache as JSON, so the same cache
has more bytes there than in the checkpoint of a worker. An embedded reactor
with no database has no checkpoint sizes: the value limit and the queue cap
apply.

A REST inject over the value limit gets `413 accumulator_event_too_large` on
every server. The log line and the error of each limit name the setting to
raise.

A value that an accumulator emits is measured as it goes to the reactor.
Where the accumulator passes the event's bytes on, that is the event plus 8
bytes: an injected event within 8 bytes of the value limit is accepted and
then not sent to the reactor. A state accumulator emits its whole window as
one value.

The counters are `cloacina_accumulator_values_over_limit_total`,
`cloacina_reactor_checkpoint_size_warnings_total` and
`cloacina_reactor_checkpoints_over_max_total`.

### Stream sources and offsets

A stream source can ask to be told what is stored (`acked = true` on the
provider's stream member). The worker tells the source how many of its items
are stored when the server has stored the checkpoint that covers them. The
Kafka provider commits its offsets from this, and nowhere else: a message
that no stored checkpoint covers is read again after a restart or a
failover. Delivery from Kafka is at least once.

This is the commit mode `after_stored` of the Kafka provider, its default.
The provider has a second mode, `commit = "auto"`: the consumer commits by
itself, also the offset of a message that is not stored. The worker refuses
that mode when it loads the reactor, and the reactor does not start. The
error names the accumulator and the reason: a failover would lose the
message. Use `auto` only in embedded use or on a server with `--single-trust`.

### Metrics

The worker has no metrics endpoint. Every 2 seconds it hands what its
reactor and accumulators recorded to its agent, the agent sends it on its
delivery WebSocket, and the server records it under the names of the
[Metrics Catalog](../../../reference/metrics-catalog/#reactors-on-agents),
with the label `tenant`. The server takes a frame only from the owner at the
current epoch.

### Single trust

With `--single-trust` the server has no graph runner: its reactors run in
the server process and their state is in the database. The
[size limits](#size-limits) apply as on an agent.

## When to use what

Use the in-process executor for one process with trusted code,
[several runners on one database](../horizontal-scaling/) when every runner
may hold database access, and the agent fleet for tasks that must not reach
the database or for untrusted tenant code. Agents expose no HTTP endpoint:
watch their logs and the server's metrics.

## See also

- [Deploy an agent fleet](../../../how-to/service/deploy-an-execution-agent-fleet/)
