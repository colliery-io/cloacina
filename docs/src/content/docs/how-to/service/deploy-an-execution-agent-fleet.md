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

Set it with `--default-executor`, `CLOACINA_DEFAULT_EXECUTOR`, or
`default_executor` in the `[server]` section of `~/.cloacina/config.toml`, in
that order of precedence. With `fleet`, the server starts whether agents run or not. A task waits until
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

   The agent refuses a key given with `--api-key` and stops at start. A key on
   the command line is in `/proc/<pid>/cmdline`, which a task can read.

On Kubernetes, run replicas of the published image
`ghcr.io/colliery-io/cloacina-agent:X.Y.Z` (the version of the server). Set
`CLOACINA_SERVER`, and give `CLOACINA_API_KEY` from a Secret. To add
capacity, add replicas. See
[How a task is placed](../../../explanation/service/execution-agent-fleet/#how-a-task-is-placed).

The options that most people set (all options are in the
[agent flag reference](../../../reference/agent-flags/)):

- [`--max-concurrency`](../../../reference/agent-flags/#cloacina-agent--max-concurrency)
  (default 4): the number of work packets that the agent runs at the same
  time.
- [`--pool`](../../../reference/agent-flags/#cloacina-agent--pool): the agent
  pool of the agent (default: the pool `default`).
- [`--cpu`](../../../reference/agent-flags/#cloacina-agent--cpu) and
  [`--memory`](../../../reference/agent-flags/#cloacina-agent--memory): the
  total CPU and memory of the agent, as Kubernetes quantities (`4`, `32Gi`).
  The server places tasks by their requests against these values. With
  neither, the server counts only the slots of the agent. See
  [worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).
- [`--drain-seconds`](../../../reference/agent-flags/#cloacina-agent--drain-seconds)
  (default 25): on SIGTERM, how long the agent lets its running work finish.
  Keep it below the termination grace period of the pod.
- [`--cache-dir`](../../../reference/agent-flags/#cloacina-agent--cache-dir):
  the cache folder of fetched package libraries. Put it on a volume that stays
  across restarts.

For JSON log lines, see [Find a Task's Logs](../find-a-tasks-logs/). For an
`https://` server behind a gateway with a private CA, see
[Transport Security](../transport-security/).

**The key and task code.** A task runs with the user ID of the agent. At
start, the agent reads `CLOACINA_API_KEY`, writes over the value in its
environment and removes the variable. A task then finds no key in `std::env`,
`os.environ` or `/proc/self/environ`. The agent refuses `--api-key`, so the
key is never in its command line. A key file stays readable by the user of
the agent. For an agent that runs untrusted tasks, give the key in
`CLOACINA_API_KEY`. See
[what a task can reach on its agent](../../../explanation/service/security-model/#what-a-task-can-reach-on-its-agent).

> **The architecture must match.** An agent loads the compiled libraries of
> the compiler (`dlopen`). Native code runs only on the target triple that it
> was compiled for, so the CPU architecture must match. See
> [multi-architecture dispatch](../../../explanation/service/execution-agent-fleet/#multi-architecture-dispatch).

## 3. Make sure that tasks run on the fleet

1. Upload a package and start a workflow:

   ```bash
   cloacinactl package upload my-workflow.cloacina
   cloacinactl workflow run my_workflow            # prints an execution id
   cloacinactl execution status <execution-id>     # -> Completed
   ```

2. Make sure that an agent ran it. The server log has
   `fleet: agent reported; reconciling via shared TaskResultHandler`, and the
   agent log shows the load of the package library.

If the task runs on `default`, check that `default_executor` resolves to
`fleet`.

## 4. Tune the failover

The server marks an agent dead after `--agent-liveness-misses` (default 3)
missed heartbeats of `--agent-heartbeat-interval-s` (default 15 s). The time
to find a dead agent is the interval × the misses. For the task time limits
and the other fleet flags of the server, see the
[server flags](../../../reference/server-flags/#cloacina-server--fleet-task-timeout-s).
For faster failover (and more heartbeat traffic), for example about 10
seconds:

```bash
CLOACINA_AGENT_HEARTBEAT_INTERVAL_S=5 CLOACINA_AGENT_LIVENESS_MISSES=2 cloacina-server ...
```

A tenant with a poll trigger or a reactor needs a running agent. Each poll
runs on an agent of the tenant
([Poll triggers on agents](../../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents)).
Each reactor runs in a worker process on one agent for as long as it stays
loaded
([Reactors on agents](../../../explanation/service/execution-agent-fleet/#reactors-on-agents)).
With an actuator, the server keeps one agent for such a tenant. With agents
that you run yourself, keep one running. The package must have a build for the
platform of that agent.

A reactor holds one slot of its agent all the time: count one slot for each
reactor of the tenant in `--max-concurrency`. A `{{ VAR }}` in the config of
an accumulator takes its value from `CLOACINA_VAR_<NAME>` in the environment
of the agent. So set there what the reactors of the tenant need (for example
`CLOACINA_VAR_KAFKA_BROKER`).

## Agent and server versions

An agent registers with its release and with the plugin interface version that
it loads. Rust packages have such a version, and Python packages with a bundled
native provider.

The rules are in
[Version skew](../../../reference/compatibility-promise/#version-skew).
Upgrade the server first, then the agents.

- **Releases.** The server refuses an agent outside its range with `400
  agent_version_unsupported`, and the message names both releases. An agent
  that sends no release counts as 0.12, and a server of 0.16 refuses each
  agent of 0.15
  ([The full stop at 0.16.0](../production-deployment/#the-full-stop-at-0160)).
  A refused agent logs the message at
  error level, and registers again every 60 seconds. It does not exit. The
  tasks of the tenant wait; they do not fail for that reason.
- **Plugin interface.** The server sends such a package only to an agent that
  loads its plugin interface version. If the live agents of the tenant and
  pool load only another version, there are two cases:
  - The package has the version of the server. The task waits, and the server
    log says
    `no agent of tenant <t>, pool <p> loads plugin interface 10 (agents here: 9)`.
    Upgrade the agents.
  - The package has an older version. The task waits until the compiler builds
    the package again. If the build does not help, the task fails at once,
    with the reason.
    [Publish the package again](../../constructors/consume-a-provider/#after-a-release-that-changes-the-plugin-interface).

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
- **Drain:** on SIGTERM, an agent takes no new work, and gives back what does
  not finish in `--drain-seconds`. After a hard kill, the sweeper recovers the
  work within the detection time.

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
# Platform admin: make the default pool of the tenant large, one task for each agent.
cloacinactl tenant pool set tenant_acme default \
  --cpu-request 2 --cpu-limit 8 --memory-request 16Gi --memory-limit 32Gi \
  --max-concurrency 1 --egress 198.51.100.0/24=443

cloacinactl tenant pool list tenant_acme
```

The HTTP form is `PUT /v1/tenants/{tenant}/pools/{pool}`. A `set` replaces
all settings of the pool: send each setting that you want to keep. The server checks the values. A malformed quantity such as `32GB`, a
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

4. Watch the pool. `cloacina_waiting_tasks{tenant="tenant_acme", pool="large"}`
   is the number of tasks of the pool that wait for room. If it stays above
   zero, the pool needs more agents (`--agents`) or larger agents.

The server packs the tasks of a pool onto its agents by their requests: an
agent with 32Gi runs one 24Gi task and three 2Gi tasks together. A memory
request is also the limit of the task. The agent stops a task that uses more,
with `task exceeded its memory limit of 24Gi`, and the other tasks continue.
Request what the task needs at its peak. A CPU request is not a limit. See
[worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).

A short task that uses little memory and runs often can skip the worker
process: mark it `inline = true`. It then runs in the agent process, with no
memory limit and no kill.

A task that is slow to load and runs every few minutes can keep its warm
worker longer: set `--warm-worker-idle-seconds 600` on the pool. Each idle
worker keeps its memory for that time (78 MiB for a Python task with pandas,
pyarrow and duckdb). See
[warm workers](../../../explanation/service/execution-agent-fleet/#warm-workers).

To use agents that you start by hand in a pool, create the pool with
`--agents 0`. Then start each agent with `--pool large`, and its `--cpu`,
`--memory`, `--max-concurrency` and `--warm-worker-idle-seconds`.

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
ServiceAccount. For the AWS providers, the trust policy of the role and EKS
Pod Identity, see [Give the Agents of a Tenant an AWS IAM
Role](../give-the-agents-of-a-tenant-an-aws-iam-role/).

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

The agent does not use the ServiceAccount API token. The token that a
workload identity webhook adds is a separate projected volume, and the pod
gets it with automount off.

A changed pod setting rolls the agents of the pool. A change of only the
annotations of a ServiceAccount does not restart pods, and a webhook acts
only when a pod starts. So also change the pod template, or delete the pods.

### Give the agents of a tenant their provider credentials

A provider member reads its credentials from the environment of the agent
(database passwords, API tokens). Put them in a Kubernetes Secret with the
name `cloacina-tenant-env`, in the namespace of the tenant
(`cloacina-tenant-<tenant>`, in lower case, with `-` for each `_`). The
tenant `tenant_acme` has the namespace `cloacina-tenant-tenant-acme`:

```bash
kubectl -n cloacina-tenant-tenant-acme create secret generic cloacina-tenant-env \
  --from-literal=POSTGRES_WAREHOUSE_HOST=db.example.internal \
  --from-literal=POSTGRES_WAREHOUSE_USER=etl \
  --from-literal=POSTGRES_WAREHOUSE_PASSWORD='…'
```

- Each agent of the tenant, in each pool, gets each key of the Secret as an
  environment variable. Each provider gives the names of the variables that
  it reads.
- The deployment team owns the Secret. Cloacina does not create it, change it
  or read it. You can fill it with the External Secrets Operator or a Vault
  agent.
- The Secret is optional. With no Secret, the agents start as before.
- A pod reads only the Secrets of its own namespace. Thus, the agents of a
  tenant never get the Secret of a different tenant.
- A key that has the name of a variable that the actuator sets
  (`CLOACINA_SERVER`, `CLOACINA_API_KEY`, `CLOACINA_AGENT_ID`) does not change
  that variable. Do not use names that start with `CLOACINA_` for other keys:
  the agent reads its settings from those names.
- Kubernetes reads the Secret when a pod starts. After you change a value,
  restart the agents of the tenant, for example with
  `kubectl -n cloacina-tenant-tenant-acme rollout restart deployment`.
- Each native provider and each task on an agent of the tenant can read
  each variable. A WASM provider member reads only the variables that its
  `env` grant names.

For the AWS providers, a role through workload identity is the other path.
The AWS keys in the Secret come before the role. See [Give the Agents of a
Tenant an AWS IAM Role](../give-the-agents-of-a-tenant-an-aws-iam-role/).

The tenant secret store (`cloacinactl secret`, [Manage
Secrets](../manage-secrets/)) is a different path, for secrets that you
set by hand and that a task reads with `context.secret`.

### Give a pool its own Secrets

A pool can name its own Kubernetes Secrets in the namespace of the tenant.
Its agents get them as environment variables, as files, or both:

```bash
cloacinactl tenant pool set acme etl --agents 2 \
  --secret-env etl-warehouse \
  --secret-file etl-tls \
  --secret-file etl-ssh=/var/run/cloacina/secrets/ssh \
  --no-tenant-env
```

| Flag | Field | What the pods get |
|---|---|---|
| `--secret-env NAME` | `secret_env` | Each key of the Secret as an environment variable, after `cloacina-tenant-env`. |
| `--secret-file NAME[=PATH]` | `secret_files` | One file per key, read-only, mode 0440, in the folder `PATH`. The default is `/var/run/cloacina/secrets/NAME`. |
| `--no-tenant-env` | `tenant_env: false` | No `cloacina-tenant-env` for this pool. |

- The pods get the `secret_env` Secrets in the order of the flags. When two
  Secrets have the same key, the later Secret wins. A variable that the
  actuator sets (`CLOACINA_SERVER`, `CLOACINA_API_KEY`, `CLOACINA_AGENT_ID`)
  wins over each Secret.
- A path must be below `/var/run/cloacina/secrets/`. Two Secrets cannot use
  the same folder, and one folder cannot be inside another.
- The server refuses the Secrets that hold its own credentials:
  `cloacina-agent-key`, `cloacina-extra-ca-bundle`, `cloacina-compiler-db`,
  `cloacina-package-sources` and `cloacina-package-sources-operator`. Use
  `tenant_env` for `cloacina-tenant-env`.
- A pool names at most 16 Secrets.
- The Secrets that a pool names are not optional. A pod waits until each
  Secret exists. The server does not read the Secrets.
- When a Secret is not there, the pool shows it in `problems`
  (`cloacinactl tenant pool get`), and the gauge
  `cloacina_pool_secret_missing` of the pool is `1`. The server reads the
  waiting reason of the pods (`CreateContainerConfigError` for
  `secret_env`) and the `FailedMount` events of the pods (`secret_files`).
  When you create the Secret, the pods start and the problem goes away. While
  the pods of a pool wait, the server does not revoke the replaced agent keys
  of the tenant.
- A pool with none of these settings gets the same Deployment as in 0.13, and
  an upgrade does not restart its pods. A change of the settings rolls the
  agents of the pool.
- `cloacinactl tenant pool set` replaces all the settings of the pool. An
  older `cloacinactl` does not know these fields, and a write from it removes
  them. Update `cloacinactl` before you use them.
- The Docker actuator ignores these settings, and logs one warning for each
  pool that sets them.

The same fields are in the body of `PUT /v1/tenants/{tenant_id}/pools/{pool}`,
in the JSON of `cloacinactl tenant pool set --file`, and in the pools of the
[tenants file](../../../reference/tenants-file/#pool-settings):

```json
{
  "max_agents": 2,
  "tenant_env": false,
  "secret_env": ["etl-warehouse"],
  "secret_files": [
    { "secret": "etl-tls" },
    { "secret": "etl-ssh", "mount_path": "/var/run/cloacina/secrets/ssh" }
  ]
}
```

### Docker actuator (one user)

The Docker actuator is for one user: a laptop, one machine, development. The
containers of all tenants run on one Docker host and join one network, with
no namespaces, no network policies and no hardened pods. For many teams, use the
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

- The actuator makes a tenant key of role `agent` for each container, and
  revokes it when the container stops.
- The actuator uses the Docker daemon that `DOCKER_HOST` names:
  `unix:///<path>` or `tcp://<host>:<port>` (no TLS). With no `DOCKER_HOST`,
  it uses `/var/run/docker.sock`. The server logs the address at start.
- `docker` refuses to start if it finds Kubernetes, if the Docker socket does
  not exist, or if `DOCKER_HOST` has a different value.
- Servers with different databases can use one Docker daemon. See
  [Two servers on one Docker daemon](#two-servers-on-one-docker-daemon).
- Of the settings of a pool, it applies the image, the memory and CPU limits
  and the max concurrency. It ignores the requests, the ServiceAccount and the
  egress rules.
- It ignores the pool Secrets and the workflow secrets of the
  [tenants file](../declare-tenants-in-git/), and logs a warning.
- It does not give the agents a tenant Secret. For providers that need
  credentials, use the Kubernetes actuator (see
  [Give the agents of a tenant their provider
  credentials](#give-the-agents-of-a-tenant-their-provider-credentials)).

#### Two servers on one Docker daemon

Each container that a server starts has the label `cloacina.deployment`. Its
value names the database of the server: the system identifier of the
PostgreSQL cluster and the oid of the database. All replicas of a server have
the same value. The server logs it at start. A server lists, counts and removes
only the containers with its own value.

The server reads the value with the PostgreSQL function `pg_control_system()`.
By default, each role can call it. If the call fails, a server with the Docker
actuator does not start.

Two servers with different databases on one daemon share:

- the CPU, the memory and the disk of the host. The build limit is for each
  server;
- the images of the daemon;
- the Docker network, when `CLOACINA_AGENT_NETWORK` has the same value for the
  two.

They do not share the build cache. Each server has its own cache volume for
each tenant.

A database that you move with a dump, or upgrade with `pg_upgrade`, gets a new
value. The server then leaves its old containers alone. Before the move, stop
the server and remove them:

```bash
docker ps -a --filter label=cloacina.deployment --format '{{.ID}} {{.Label "cloacina.deployment"}}'
docker rm -f <container id>
```

A copy of the PostgreSQL data folder keeps the value. Do not use one daemon for
a server on such a copy and the server on the original.

### Kubernetes actuator (production)

On Kubernetes, the Helm chart sets up the actuator (`fleet.actuator=kubernetes`).
It scales an agent Deployment in the own namespace of each tenant, with
least-privilege RBAC, hardened pods with no probes and no ServiceAccount
token, and a `NetworkPolicy` for each tenant. See
[Deploying to Kubernetes](../deploying-to-kubernetes/#hardened-agent-pods--networkpolicy).

Two servers with different databases in one cluster need two namespace
prefixes. See
[Two deployments in one cluster](../deploying-to-kubernetes/#two-deployments-in-one-cluster).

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
(`desired_agents`, `live_agents`, `problems`) and the `cloacina_fleet_pool_*`
gauges.

The agents that a scale-down or a roll stops drain first. On the server, set
`CLOACINA_AGENT_DRAIN_SECONDS` to the longest task time limit of your pools, so that
a roll lets the running tasks finish. See
[Stopping an agent](../../../explanation/service/execution-agent-fleet/#stopping-an-agent).

## See also

- [Execution-Agent Fleet](../../../explanation/service/execution-agent-fleet/): how the fleet works.
- [Give the Agents of a Tenant an AWS IAM Role](../give-the-agents-of-a-tenant-an-aws-iam-role/): workload identity for the AWS providers.
- [CLI Reference](../../../reference/cli/#agent): `cloacina-agent` and the fleet flags of the server.
- [Environment Variables](../../../reference/environment-variables/#agent): the variables of the agent and the fleet.
- [Metrics Catalog](../../../reference/metrics-catalog/): the `cloacina_fleet_*` series.
