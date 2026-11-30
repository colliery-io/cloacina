---
title: "Deploy an Execution-Agent Fleet"
description: "Run tasks on a pool of cloacina-agent processes with no database access: send tasks to the fleet, run agents, verify, tune liveness, and operate the fleet"
sidebar:
  order: 58
---

This page tells you how to set up an
[agent fleet](../../../explanation/service/execution-agent-fleet/): a pool of
`cloacina-agent` processes that run the tasks the server sends them. The
agents have no database access. The explanation page tells you *why* the
fleet exists and how it works. This page gives the procedure.

## Prerequisites

- A running `cloacina-server` (see [Deploying the API Server](../deploying-the-api-server/)).
- A running `cloacina-compiler`, so that the server has compiled packages for
  the agents to fetch (see [Running the Compiler](../running-the-compiler/)).
- An API key of the tenant whose work the fleet runs. **The tenant of the
  agent's API key sets which tasks the agent can get.** Choose the tenant
  with care.
- A network path from the agents to the server over HTTP and WebSocket.
- On each agent host: the shared libraries that compiled packages link
  (`libpq`, `libpython`, `libssl`, `libsasl2` and others). The published agent
  image has them. On a host that you set up yourself, install them. If they
  are missing, the agent cannot load a package (`dlopen` fails).

## 1. Send tasks to the fleet

One server setting sets where tasks run: the **default executor**. The server
sends each task to that executor. There is no matching for each task.

- `fleet` is the default. The server sends all work to the agent fleet and
  runs no tenant code in its own process.
- `default` is the thread executor in the server process. It needs
  `--single-trust`; see
  [Tenant code and the server process](../../../explanation/service/security-model/#tenant-code-and-the-server-process).

You can set the executor in the `[server]` section of
`~/.cloacina/config.toml`. `cloacinactl server start` reads it and gives it to
the `cloacina-server` binary:

```toml
[server]
default_executor = "fleet"
```

You can also set it on the binary or in the environment. The order is: the
flag or the environment variable, then `config.toml`, then the default
(`fleet`).

```bash
# These three forms do the same thing:
cloacina-server --default-executor fleet --bind 0.0.0.0:8080
CLOACINA_DEFAULT_EXECUTOR=fleet cloacina-server --bind 0.0.0.0:8080
cloacinactl server start --default-executor fleet
```

With `fleet`, the server starts whether agents run or not. A task waits until
an agent of its tenant can take it. If the key does not name a registered
executor, the server stops at start with an error that lists the valid keys.

## 2. Run the agents

Each agent is a separate `cloacina-agent` process. It needs a server URL and
an API key of role `agent` of the tenant whose work it runs. No other role can
register an agent, and the bootstrap key cannot.

1. As a tenant admin or the platform admin, create the key:

   ```bash
   curl -s -X POST http://cloacina-server:8080/v1/tenants/acme/keys \
     -H "Authorization: Bearer $ADMIN_KEY" \
     -H "Content-Type: application/json" \
     -d '{"name": "acme-agents", "role": "agent"}' | jq -r '.key'
   ```

2. Start the agent with the key in `CLOACINA_API_KEY`:

   ```bash
   export CLOACINA_API_KEY=<the key>
   cloacina-agent \
     --server http://cloacina-server:8080 \
     --max-concurrency 4
   ```

   The agent refuses a key given with `--api-key` and stops at start: a key on
   the command line is in `/proc/<pid>/cmdline`, which a task can read.

On Kubernetes you can use the published image,
`ghcr.io/colliery-io/cloacina-agent:X.Y.Z` (the version of the server). Run N
replicas. Point each at the server, and give the key from a Secret:

```yaml
env:
  - name: CLOACINA_SERVER
    value: "http://cloacina-server:8080"
  - name: CLOACINA_API_KEY
    valueFrom:
      secretKeyRef: { name: cloacina-agent, key: api-key }
args: ["--max-concurrency", "4"]
```

To add capacity, add replicas. The server puts each task on a live agent of
its pool that has a free slot and room for the requests of the task
([How a task is placed](../../../explanation/service/execution-agent-fleet/#how-a-task-is-placed)).
Useful options (all options are in the [CLI reference](../../../reference/cli/#agent)):

- `--max-concurrency <N>` / `CLOACINA_AGENT_MAX_CONCURRENCY` (default 4): the
  number of work packets that the agent runs at the same time. A full agent
  refuses more work.
- `--pool <NAME>` / `CLOACINA_AGENT_POOL`: the agent pool of the agent
  (default: the pool `default`).
- `--cpu <QTY>` / `CLOACINA_AGENT_CPU` and `--memory <QTY>` /
  `CLOACINA_AGENT_MEMORY`: the total CPU and memory of the agent, as
  Kubernetes quantities (`4`, `32Gi`). These are the limits of its pod. The
  server places tasks by their requests against these values. With neither,
  the server counts only the slots of the agent.
- `--reserved-memory <QTY>` / `CLOACINA_AGENT_RESERVED_MEMORY` (default
  `128Mi`): the part of `--memory` that the agent keeps for itself. The agent
  offers the rest to tasks. The memory request of a task is its limit. A task
  with no request gets the offered memory divided by `--max-concurrency`. See
  [worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).
- `--task-address-space-factor <N>` /
  `CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR` (default 8): the address-space
  limit of the worker process of a task, as a multiple of its memory limit.
  `0` sets no limit.
- `--warm-workers <N>` / `CLOACINA_AGENT_WARM_WORKERS` (default: the value of
  `--max-concurrency`): the number of idle
  [warm workers](../../../explanation/service/execution-agent-fleet/#warm-workers)
  that the agent keeps. The next task of the same package version and tenant
  then does not load the package again. `0` keeps none.
  `--warm-worker-idle-seconds` (60), `--warm-worker-max-jobs` (100) and
  `--warm-worker-max-memory-percent` (50) set when a warm worker ends.
- `--drain-seconds <N>` / `CLOACINA_AGENT_DRAIN_SECONDS` (default 25): on
  SIGTERM, how long the agent lets its running work finish. Then it gives the
  rest back to the server and exits. Keep it below the termination grace
  period of the pod.
- `--cache-dir <PATH>` / `CLOACINA_AGENT_CACHE_DIR`: the cache folder of
  fetched package libraries (default `<TMPDIR>/cloacina-agent-cache`). Put it
  on a volume that stays across restarts, so that the agent does not fetch the
  libraries again.
- `--capabilities a,b`: free-form tags that the agent gives at registration.
- `--log-format json` / `CLOACINA_AGENT_LOG_FORMAT`: one JSON object for each
  log line. The lines that the agent writes while a task runs hold the IDs of
  the task. For agents that the fleet actuator of the server starts, set the
  same variable in the environment of the server. See
  [Find a Task's Logs](../find-a-tasks-logs/).
- `--task-output-masking <BOOL>` / `CLOACINA_AGENT_TASK_OUTPUT_MASKING`
  (default `true`): replace the exact values of the secrets of a task with
  `***` in the output that the agent logs and sends with the result.
- `--api-key-file <PATH>` / `CLOACINA_API_KEY_FILE`: read the key from a file,
  in place of `CLOACINA_API_KEY`.
- `--ca-file <PATH>` / `CLOACINA_AGENT_CA_FILE`: trust the CA certificates of
  a PEM file, in addition to the system roots. Use it for an `https://` server
  behind a gateway with a private CA. See [Transport Security](../transport-security/).

**The key and task code.** A task runs in a worker process that the agent
starts, with the user ID and the environment of the agent. A task marked
`inline` runs in the agent process. At start, the agent reads
`CLOACINA_API_KEY`. It writes over the value in its start-time environment and
removes the variable. A task then finds no key in `std::env`, `os.environ` or
`/proc/self/environ`, and a worker process starts with no key. The agent
refuses `--api-key`, so the key is never in its command line. A key file stays
readable by the user of the agent. For an agent that runs untrusted tasks, give
the key in `CLOACINA_API_KEY`. See
[what a task can reach on its agent](../../../explanation/service/security-model/#what-a-task-can-reach-on-its-agent).

> **The architecture must match.** An agent loads the compiled libraries of
> the compiler (`dlopen`). Native code runs only on the target triple that it
> was compiled for, so the CPU architecture must match. See
> [multi-architecture dispatch](../../../explanation/service/execution-agent-fleet/#multi-architecture-dispatch).

## 3. Make sure that tasks run on the fleet

With `default_executor = "fleet"`, each task runs on the fleet.

1. Upload a package and start a workflow:

   ```bash
   cloacinactl package upload my-workflow.cloacina
   cloacinactl workflow run my_workflow            # prints an execution id
   ```

2. Check the execution:

   ```bash
   cloacinactl execution status <execution-id>     # -> Completed
   ```

3. Make sure that an agent ran it, not the `default` executor:

   - **Server log:** `fleet: agent reported; reconciling via shared TaskResultHandler`.
   - **Agent log:** the agent loads the library of the package.
   - **Metrics:** `/metrics` shows the `cloacina_fleet_*` and
     `cloacina_delivery_outbox_open` series.

If the task runs on `default`, the server does not use the fleet. Check that
`default_executor` resolves to `fleet` (`[server]` in `config.toml`,
`CLOACINA_DEFAULT_EXECUTOR`, or `--default-executor`).

## 4. Tune the failover

Two server flags set how fast the server finds a dead agent and takes back
its work:

| Flag / env | Default | Effect |
|---|---|---|
| `--agent-heartbeat-interval-s` / `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | `15` | The heartbeat interval that the server gives to agents, and the interval of its sweep. |
| `--agent-liveness-misses` / `CLOACINA_AGENT_LIVENESS_MISSES` | `3` | The missed heartbeats after which the server marks an agent dead. |

More fleet flags of the server:

| Flag / env | Default | Effect |
|---|---|---|
| `--fleet-task-timeout-s` / `CLOACINA_FLEET_TASK_TIMEOUT_S` | `300` | Time limit (seconds) of a fleet task that sets none of its own. |
| `--fleet-task-timeout-max-s` / `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | `86400` | The longest time limit that a task can get. A task that asks for more gets this value. |
| `--fleet-artifact-fetch-wait-s` / `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | `300` | How long a task waits, for each attempt, while agents cannot fetch its package artifact. After that the attempt fails. `0`: the first failed fetch fails the attempt. |
| `--fleet-poll-timeout-s` / `CLOACINA_FLEET_POLL_TIMEOUT_S` | `30` | Time limit of one poll of a poll trigger on an agent. The server waits this value plus 10 s for the answer. |
| `--fleet-graph-firings` / `CLOACINA_FLEET_GRAPH_FIRINGS` | `inline` | Where an agent runs a computation-graph firing: `inline` (in the agent process) or `worker` (in a worker process, with the limits of a task). |

A tenant with a poll trigger or a Python poll accumulator needs a running
agent: each poll runs on an agent of the tenant
([Poll triggers on agents](../../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents)).
With an actuator, the server keeps one agent for such a tenant. With agents
that you run yourself, keep one running. The server never sends a poll to an
agent of a release from before poll packets.

The time to find a dead agent is the interval × the misses. For faster
failover (and more heartbeat traffic), for example about 10 seconds:

```bash
CLOACINA_AGENT_HEARTBEAT_INTERVAL_S=5 CLOACINA_AGENT_LIVENESS_MISSES=2 cloacina-server ...
```

## Agent and server versions

An agent registers with its release and with the plugin interface version of
the Rust packages that it loads.

- **Releases.** The server accepts an agent of its own minor (up to its own
  patch) and of the previous minor. Upgrade the server first, then the agents.
  The server refuses an older or a newer agent with `400
  agent_version_unsupported`. The message names both releases, for example
  `agent 0.12.3 is older than this server accepts (0.13 or 0.14; server
  0.14.1): upgrade the agent`. An agent that sends no release (one from before
  0.13) counts as 0.12. A refused agent writes the message of the server to
  its log at error level, and registers again every 60 seconds. It does not
  exit. While only refused agents exist, the tasks of the tenant wait. They do
  not fail for that reason.
- **Plugin interface.** The compiler records on each Rust package the plugin
  interface version that it built the package for. The server sends such a
  package only to an agent that reports the same number. An agent that
  reports no number gets no such package. Python packages, and Rust packages
  built before the record, go to any agent. If no agent of the tenant and pool
  loads the interface of the package, the task waits. The server log then
  says `no agent of tenant <t>, pool <p> loads plugin interface 8 (agents
  here: 7); upgrade the agents, or build the package again with a compiler of
  their release`. Upgrade the agents, or build the package again with a
  compiler of their release.

## 5. Operate the fleet

- **The loss of an agent is safe.** When an agent dies, the sweeper gives its
  work in progress to a live agent of the same tenant, and the task completes
  there. The workflow does not fail. The work runs again from the start, so
  make fleet tasks idempotent.
- **Watch these signals:**
  - `cloacina_delivery_outbox_open` goes up: delivery has stopped (often no
    live agent for the work of a tenant, or agents cannot connect).
  - `cloacina_fleet_agents_evicted_total` goes up: agents die or connect and
    disconnect again and again.
  - `cloacina_fleet_work_reassigned_total`: how much work of crashed agents
    goes to other agents.
- **Capacity:** if `cloacina_delivery_outbox_open` grows under steady load,
  add agents or increase `--max-concurrency`.
- **Drain:** on SIGTERM, an agent takes no new work. It lets its running work
  finish for up to `--drain-seconds`, then gives the rest back to the server
  and exits. After a hard kill, the reclaim path recovers the work within the
  detection time.

## Let the server make the agents

All of the above runs agents by hand. The server can also make and scale a
pool of agents for each tenant, on a platform that you choose (a fleet
actuator). This is off by default (`CLOACINA_FLEET_ACTUATOR=none`). Turn it on
for one platform.

### Capacity limits and self-service provision

Each tenant has an **effective limit**. It is the platform default
(`CLOACINA_DEFAULT_MAX_AGENTS`, default 4), unless a platform admin gives the
tenant its own limit. Each tenant also has a **`desired_count`** in
`[0, effective_limit]`, which the tenant sets itself through the
[tenant agent fleet API](../../../reference/http-api/#tenant-agent-fleet). A
provision call only sets the target. An actuator (below) makes the running
agents.

```bash
# Tenant admin: read, then scale the fleet of this tenant (+1 / -1).
curl -H "Authorization: Bearer $TENANT_ADMIN_KEY" \
  http://cloacina-server:8080/v1/tenants/tenant_acme/fleet
curl -X POST -H "Authorization: Bearer $TENANT_ADMIN_KEY" \
  http://cloacina-server:8080/v1/tenants/tenant_acme/fleet/provision   # → 409 at capacity

# Platform admin: raise the limit of the tenant.
curl -X POST -H "Authorization: Bearer $ADMIN_KEY" \
  -H "content-type: application/json" -d '{"max_agents": 8}' \
  http://cloacina-server:8080/v1/tenants/tenant_acme/limits
```

`POST /v1/tenants` sets the `desired_count` of a new tenant to
`min(CLOACINA_INITIAL_AGENTS, CLOACINA_DEFAULT_MAX_AGENTS)` (default 1). To
turn this off, set `CLOACINA_INITIAL_AGENTS=0`.

### Size the agents: pools

The server groups the managed agents of a tenant in pools. Each pool has its
own size. Each tenant has the pool `default`. A platform admin sets the
settings of a pool. Each field is optional. A field that is not there means
the server-wide default.

```bash
# Platform admin: make the default pool of the tenant large, one task for each
# agent, with a cloud identity and a path to object storage.
curl -X PUT -H "Authorization: Bearer $ADMIN_KEY" \
  -H "content-type: application/json" \
  http://cloacina-server:8080/v1/tenants/tenant_acme/pools/default -d '{
    "cpu_request": "2", "cpu_limit": "8",
    "memory_request": "16Gi", "memory_limit": "32Gi",
    "max_concurrency": 1,
    "service_account_name": "team-data",
    "service_account_annotations": {
      "eks.amazonaws.com/role-arn": "arn:aws:iam::000000000000:role/example-team"
    },
    "extra_egress": [
      { "cidr": "198.51.100.0/24", "ports": [{ "port": 443 }] }
    ]
  }'

# The same with cloacinactl.
cloacinactl tenant pool set tenant_acme default \
  --cpu-request 2 --cpu-limit 8 --memory-request 16Gi --memory-limit 32Gi \
  --max-concurrency 1 --service-account team-data \
  --service-account-annotation eks.amazonaws.com/role-arn=arn:aws:iam::000000000000:role/example-team \
  --egress 198.51.100.0/24=443

cloacinactl tenant pool list tenant_acme
```

`PUT` replaces all settings of the pool: send each setting that you want to
keep. The server checks the values. A malformed quantity such as `32GB`, a
request above its limit, or a CIDR block with host bits set gives a `400`.
The actuator applies the settings at its next tick (30 s by default), and
Kubernetes rolls the agents of the pool.

### Run large tasks in their own pool

In this example, most tasks of a tenant are small, and some need about 32 GB.
The large tasks run in a second pool.

1. Create the pool. Its limits are what one agent of the pool can hold.

   ```bash
   cloacinactl tenant pool set tenant_acme large --cpu-limit 4 \
     --memory-limit 32Gi --memory-request 16Gi --max-concurrency 8 \
     --min-agents 0 --agents 2
   ```

   The pool scales between `--min-agents` (`min_agents`) and `--agents`
   (`max_agents`) on the work that waits for it. With `0`, it has no agent
   until a large task waits. It goes back to no agent after it has been idle
   for `CLOACINA_AUTOSCALE_IDLE_S` (300 s). Without `--min-agents`, it runs
   exactly `--agents` agents. The agent limit of the tenant does not count
   it. See
   [How a pool scales](../../../explanation/service/execution-agent-fleet/#how-a-pool-scales).

2. Name the pool on the tasks that need it, with what each one needs.

   ```rust
   #[task(pool = "large", cpu = "2", memory = "24Gi")]
   pub async fn load_history(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
   ```

   ```python
   @cloaca.task(pool="large", cpu="2", memory="24Gi")
   def load_history(context):
       return context
   ```

   A task with no `pool` stays on `default`.

3. Create the pool before you publish. Then publish the package. If a task
   names a pool that the tenant does not have, or requests more than one
   agent of its pool holds, the package fails. `cloacinactl package inspect
   <id>` then shows build status `failed` and an error that names the task.

4. Watch the pool.
   `cloacina_waiting_tasks{tenant="tenant_acme", pool="large"}` is the number
   of tasks of the pool that wait for room.
   `cloacina_oldest_waiting_task_age_seconds` with the same labels is how long
   the oldest has waited. If the count stays above zero, the pool needs more
   agents (`--agents`) or larger agents.

The server packs the tasks of a pool onto its agents by their requests. An
agent with 32Gi keeps 128Mi for itself. It runs one 24Gi task and three 2Gi
tasks together. A second 24Gi task waits for room, or goes to the other agent
of the pool. The rule is in
[How a task is placed](../../../explanation/service/execution-agent-fleet/#how-a-task-is-placed).

A memory request is also the limit of the task. The agent runs each task in a
worker process. It stops a task that uses more memory than it requested. The
task fails with `task exceeded its memory limit of 24Gi`, and the other tasks
on the agent continue. Request what the task needs at its peak. A task with
no memory request gets a share of the agent as its limit. A CPU request is
not a limit. See
[worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits)
for what the agent enforces and what it does not.

A task that is short, uses little memory and runs often can skip the worker
process. Mark it `inline = true` (`#[task(inline = true)]`,
`@cloaca.task(inline=True)`). It then runs in the agent process, with no
memory limit and no kill.

To use agents that you start by hand in a pool:

1. Create the pool with `--agents 0`:

   ```bash
   cloacinactl tenant pool set tenant_acme large --cpu-limit 4 --memory-limit 32Gi --agents 0
   ```

2. Give each agent its pool and its size:

   ```bash
   cloacina-agent --server http://cloacina-server:8080 --api-key-file /run/secrets/agent-key \
     --pool large --cpu 4 --memory 32Gi --max-concurrency 8
   ```

An agent with no `--cpu` and no `--memory` reports no size. The server then
counts only its slots (`--max-concurrency`).

To remove a pool:

1. Set the pool to 0 agents:

   ```bash
   cloacinactl tenant pool set tenant_acme large --agents 0
   ```

2. Wait until its agents have stopped.
3. Delete the pool:

   ```bash
   cloacinactl tenant pool delete tenant_acme large
   ```

See [Agent pools](../../../explanation/service/execution-agent-fleet/#agent-pools)
for how a change gets to the agents, and what the identity and egress
settings do.

### Give a pool a cloud identity

Cloacina has no code for a specific cloud. A pool has four generic settings,
and you set up the workload identity of a cloud with them:

| Setting | What the actuator does |
|---|---|
| `service_account_name`, `service_account_annotations` | Creates the ServiceAccount in the tenant namespace with the annotations. The pods of the pool run as it. |
| `pod_labels` | Adds the labels to the pods of the pool. |
| `pod_annotations` | Adds the annotations to the pods of the pool. |
| `automount_service_account_token` | Sets the field of that name on the pod. Not set: `false`, and the pod mounts no ServiceAccount token. |

The three recipes below are examples of these settings. The account IDs, role
names and addresses are placeholders. Each recipe shows only the identity
settings. `set` replaces all settings of a pool, so give the resources of the
pool in the same command. You set up the cloud side yourself: the role, its
trust in the identity provider of the cluster, and its permissions.

**Amazon EKS, IAM roles for service accounts.** An annotation on the
ServiceAccount names the role. A webhook in the cluster then adds a projected
token volume and environment variables to the pods that use the
ServiceAccount.

```bash
cloacinactl tenant pool set tenant_acme default \
  --service-account team-data \
  --service-account-annotation eks.amazonaws.com/role-arn=arn:aws:iam::000000000000:role/example-team \
  --automount-service-account-token false \
  --egress 198.51.100.0/24=443
```

**Google GKE, Workload Identity.** An annotation on the ServiceAccount names
the Google service account. Pods get credentials from the metadata server of
the node.

```bash
cloacinactl tenant pool set tenant_acme default \
  --service-account team-data \
  --service-account-annotation iam.gke.io/gcp-service-account=example-team@example-project.iam.gserviceaccount.com \
  --egress 198.51.100.0/24=443
```

**Azure AKS, Workload Identity.** An annotation on the ServiceAccount names the
client ID, and a label on the pod turns on the webhook for it. The webhook adds
a projected token volume and environment variables.

```bash
cloacinactl tenant pool set tenant_acme default \
  --service-account team-data \
  --service-account-annotation azure.workload.identity/client-id=00000000-0000-0000-0000-000000000000 \
  --pod-label azure.workload.identity/use=true \
  --automount-service-account-token false \
  --egress 198.51.100.0/24=443
```

**Egress.** A managed agent can reach only cluster DNS and the server. So the
pool needs egress rules for the identity service and for the services that
the task calls. `198.51.100.0/24` above is a placeholder for your real
ranges. The rules are CIDR blocks, not host names. For an endpoint whose
addresses change, use a private endpoint in your network (its subnet is a
fixed range), or the published ranges of the provider.

- **EKS:** the AWS STS endpoint on port 443, where the pod exchanges its token
  for credentials. Also the endpoints of the services that the task calls
  (object storage, the catalog) on 443.
- **GKE:** the metadata server of the node, a link-local address that your GKE
  documentation gives with its port. Also the Google APIs that the task calls,
  on 443.
- **Azure:** the Microsoft Entra login endpoint on port 443, where the pod
  exchanges its token. Also the endpoints of the services that the task calls,
  on 443.

The network plugin of the cluster decides how an `ipBlock` rule applies to an
address on the node, such as a metadata server. Follow the documentation of
the plugin for that address. A missing rule fails closed: the task gets a
network timeout.

**The mounted Kubernetes token.** The pods of a pool mount no ServiceAccount
API token unless the pool sets `--automount-service-account-token true`. The
agent does not use that token. The token that a workload identity webhook adds
is a separate projected volume, and the pod still gets it.

A changed label, annotation, ServiceAccount or automount setting changes the
pod template, so the actuator rolls the agents of the pool. A change of only
the annotations of a ServiceAccount does not restart pods. A webhook acts
only when a pod starts. So also change something in the pod template, or
delete the pods.

### Docker actuator (one user)

The Docker actuator is for one user: a laptop, one machine, development. It
is not for many teams on one server. The containers of all tenants run on one
Docker host and join one network. There are no namespaces, no network
policies and no hardened pods. So nothing at the host or network level keeps
the containers of one tenant from those of another. For many teams, use the
[Kubernetes actuator](#kubernetes-actuator-production). At start, the server
logs a warning when the actuator is `docker` and more than one tenant exists
(`public` counts as one).

The Docker actuator starts and stops `cloacina-agent` **containers** to match
the `desired_count` of each tenant:

```bash
CLOACINA_FLEET_ACTUATOR=docker \
CLOACINA_AGENT_IMAGE=cloacina-agent:latest \
CLOACINA_AGENT_NETWORK=cloacina_net \
CLOACINA_AGENT_SERVER_URL=http://server:8080 \
cloacina-server --default-executor fleet --bind 0.0.0.0:8080
```

- The actuator makes a tenant key of role `agent` for each container. It gives
  the key to the container as `CLOACINA_API_KEY`, and revokes it when the
  container stops. You do not manage agent keys yourself.
- The platform guard **fails closed**: `docker` refuses to start if it finds
  Kubernetes, or if it finds no Docker socket.
- Of the settings of a pool, it applies the image, the memory and CPU limits
  and the max concurrency. It replaces the containers of a pool whose
  settings changed. Resource requests, the ServiceAccount and the egress rules
  have no Docker equivalent, and the actuator ignores them.

For production and for many tenants, use the
[Kubernetes actuator](../deploying-to-kubernetes/#fleet-actuator-kubernetes--rbac).
It scales an agent Deployment in the own namespace of each tenant, with
least-privilege RBAC and a network policy for each tenant.

### Kubernetes actuator (production)

On Kubernetes, the Helm chart sets up the actuator (`fleet.actuator=kubernetes`).
It gives least-privilege RBAC and a namespace for each tenant. It also
hardens the fleet for a production cluster:

- **Agent pods that pass `restricted`.** The pods run as uid and gid `10001`
  (not root), drop all capabilities, and use `readOnlyRootFilesystem` with
  `emptyDir` volumes for the writable paths of the agent. They use
  `seccompProfile: RuntimeDefault`, and resource requests and limits from
  `fleet.agentResources`. The pods have **no probes**, because the agent has
  no health endpoint. The heartbeat and eviction sweep of the server tracks
  liveness. `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` and
  `CLOACINA_AGENT_LIVENESS_MISSES` tune it.
- **No ServiceAccount token.** The pods set
  `automountServiceAccountToken: false`. The agent never calls the Kubernetes
  API.
- **A `NetworkPolicy` for each tenant** (`fleet.networkPolicy.enabled`, on by
  default). It denies all ingress. It allows egress only to DNS and the
  `cloacina-server`, plus the extra egress rules of each pool for the pods of
  that pool. This is defense in depth: the access checks of the server stay
  the real boundary.

See [Deploying to Kubernetes: hardened agent pods](../deploying-to-kubernetes/#hardened-agent-pods--networkpolicy)
for all values.

### Autoscaler tuning

When an actuator is on, a control loop runs on the leader replica. It sets the
count of each pool from the waiting work that does not fit on its agents, and
reconciles the pool toward that count
([How a pool scales](../../../explanation/service/execution-agent-fleet/#how-a-pool-scales)).
Tune it with the `CLOACINA_AUTOSCALE_*` variables (idle time, cooldown between
scale-downs, the floor of `default`, tick interval). See
[Environment Variables](../../../reference/environment-variables/#autoscaler).
To stop automatic scaling, set `CLOACINA_AUTOSCALE=false`. You then set
`desired_count` yourself through the provision API, and reconciliation
continues.

To watch a pool, use `cloacinactl tenant pool get <tenant> <pool>`
(`desired_agents`, `live_agents`) and the `cloacina_fleet_pool_*` gauges.

The agents that a scale-down or a roll stops drain first. On the server, set
`CLOACINA_AGENT_DRAIN_SECONDS` to the longest task time limit of your pools, so that
a roll lets the running tasks finish. See
[Stopping an agent](../../../explanation/service/execution-agent-fleet/#stopping-an-agent).

## See also

- [Execution-Agent Fleet](../../../explanation/service/execution-agent-fleet/): how the fleet works.
- [CLI Reference](../../../reference/cli/#agent): `cloacina-agent` and the fleet flags of the server.
- [Environment Variables](../../../reference/environment-variables/#agent): the variables of the agent and the fleet.
- [Metrics Catalog](../../../reference/metrics-catalog/): the `cloacina_fleet_*` series.
