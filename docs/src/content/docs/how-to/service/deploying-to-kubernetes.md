---
title: "Deploying to Kubernetes (Helm)"
description: "Install cloacina-server on Kubernetes using the official Helm chart"
sidebar:
  order: 57
---

The release workflow publishes the official Helm chart of `cloacina-server` as
an OCI artifact at `ghcr.io/colliery-io/charts/cloacina-server`. The chart of
the agents is at `ghcr.io/colliery-io/charts/cloacina-agent`. Both charts have
the version of the release. This page tells you how to install, configure and
upgrade the server chart. The examples use `X.Y.Z` for the release version.
For all values, see the
[chart README](https://github.com/colliery-io/cloacina/blob/main/charts/cloacina-server/README.md).

## Prerequisites

- `kubectl`, and `helm` 3.8 or later (for OCI support).
- A PostgreSQL server that the cluster can reach (a managed service, or the
  bundled subchart for demonstrations).

## Install

Use one of the three procedures below. The chart fails if you choose none of
them, or more than one.

### Your own PostgreSQL (recommended)

```sh
helm install cloacina \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z \
  --set database.url=postgres://cloacina:cloacina@postgres.svc:5432/cloacina \
  --set fleet.actuator=kubernetes
```

Give each install a database of its own. Two installs with two databases on one
PostgreSQL server cannot have a tenant of the same name. See
[One PostgreSQL server for each deployment](../../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).

### A Secret with `DATABASE_URL`

1. Create the Secret:

   ```sh
   kubectl create secret generic cloacina-db \
     --from-literal=DATABASE_URL=postgres://cloacina:s3cr3t@postgres.svc:5432/cloacina
   ```

2. Install the chart:

   ```sh
   helm install cloacina \
     oci://ghcr.io/colliery-io/charts/cloacina-server \
     --version X.Y.Z \
     --set databaseUrlSecretRef.name=cloacina-db \
     --set fleet.actuator=kubernetes
   ```

### Bundled PostgreSQL (demonstration or development)

:::caution
Do not use the bundled PostgreSQL in production. The Helm values hold its
credentials. Nothing backs up its PVC unless you run the backup yourself.
:::

```sh
helm install cloacina \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z \
  --set postgresql.enabled=true \
  --set postgresql.auth.password=$(openssl rand -hex 16) \
  --set fleet.actuator=kubernetes
```

This turns on the `postgresql` subchart of the chart: a Deployment, a Service
and a PVC for the official `docker.io/library/postgres` image. With an empty
`postgresql.auth.password`, the chart generates a password and keeps it in
the Secret `<release>-postgresql` across upgrades.

## Where tenant tasks run

The server runs no tenant code in its own process. It loads each package from
the metadata document that its compiler stored, and it sends each task to an
agent of the tenant. See the
[security model](../../../explanation/service/security-model/#tenant-code-and-the-server-process).
The chart fails at render unless you say where the agents come from:

| Value | Agents | What runs in the server |
|---|---|---|
| `fleet.actuator=kubernetes` | the server makes them, in the namespace of each tenant ([below](#fleet-actuator-kubernetes--rbac)) | no tenant code |
| `fleet.externalAgents=true` | you run them, for example with the `cloacina-agent` chart ([Deploy an agent fleet](../deploy-an-execution-agent-fleet/)) | no tenant code |
| `server.singleTrust=true` | none | the packages of all tenants load in the server process, and their tasks run there |

With `fleet.actuator=kubernetes` or `fleet.externalAgents=true`, a task waits
until an agent of its tenant can take it.

- **Polls and reactors.** The polls of a poll trigger run on an agent of the
  tenant. Each reactor of a tenant runs in a worker process on one of its
  agents for as long as the reactor stays loaded. With `fleet.actuator=kubernetes`,
  the server keeps one agent for such a tenant. With
  `fleet.externalAgents=true`, keep one agent of each such tenant running. See
  [Poll triggers on agents](../../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents)
  and [Reactors on agents](../../../explanation/service/execution-agent-fleet/#reactors-on-agents).
- **Variables of a reactor.** A `{{ VAR }}` in the config of an accumulator
  (for example a Kafka broker) takes its value from `CLOACINA_VAR_<NAME>`. The
  variable is in the environment of the agent, not of the server.

`server.singleTrust=true` is for a server where you trust each tenant as much
as the server: one team, or one person. The code of each tenant can then
reach the database, the secrets key and the data of the other tenants. The
chart gives `--single-trust`, and the server logs a warning at start.

To upgrade a chart of a release before this setting, see the upgrade notes
in the [changelog](https://github.com/colliery-io/cloacina/blob/main/CHANGELOG.md).

## Pin the bootstrap API key

By default, `cloacina-server` makes a random bootstrap key (see
[The bootstrap key](../deploying-the-api-server/#the-bootstrap-key)). It writes the key to `/home/cloacina/.cloacina/bootstrap-key` in
the pod that logged `Bootstrap admin key written`. The log line does not hold
the key. The home folder is an `emptyDir`, so a restart of the pod deletes the
file. Read it at once:

```sh
kubectl exec <pod> -- cat /home/cloacina/.cloacina/bootstrap-key
```

To pin a key that you choose:

1. Create a Secret with the key:

   ```sh
   kubectl create secret generic cloacina-bootstrap \
     --from-literal=bootstrap-key=$(openssl rand -hex 32)
   ```

2. Upgrade the release with the Secret:

   ```sh
   helm upgrade --install cloacina \
     oci://ghcr.io/colliery-io/charts/cloacina-server \
     --version X.Y.Z \
     --set apiKeySecretRef.name=cloacina-bootstrap \
     --reuse-values
   ```

The chart gives the Secret to the container as `CLOACINA_BOOTSTRAP_KEY`.

Then rotate the key:

1. Make a second platform admin key with
   `cloacinactl key create <name> --platform-admin`, and store it.
2. Revoke the bootstrap key.
3. Remove `apiKeySecretRef` and the Secret.

The server never accepts a revoked value again: a later bootstrap with it
fails the start. See
[Configure a multi-tenant deployment](../configure-multi-tenant-deployment/#5-rotate-the-bootstrap-key).

## Ingress and TLS

1. Write the Ingress values:

   ```yaml
   # values-prod.yaml
   ingress:
     enabled: true
     className: nginx
     hosts:
       - host: cloacina.example.com
         paths:
           - path: /
             pathType: Prefix
     tls:
       - secretName: cloacina-tls
         hosts:
           - cloacina.example.com
   ```

2. Apply them:

   ```sh
   helm upgrade --install cloacina \
     oci://ghcr.io/colliery-io/charts/cloacina-server \
     --version X.Y.Z \
     --values values-prod.yaml
   ```

With cert-manager, put the annotation `cert-manager.io/cluster-issuer` in
`ingress.annotations` to get the certificate.

`ingress.tls` is for clients outside the cluster. In the cluster the server
serves plain HTTP. For TLS between the agents and the server replicas, use a
service mesh or a gateway. See [Transport Security](../transport-security/).

## Network policies

The chart closes its ports by default: the API port, the port of the chart's
compiler and the bundled PostgreSQL. The policies need a CNI that enforces
NetworkPolicy. The `*.networkPolicy.from` values name the peers that can
reach each port.

Name the ingress controller. If you do not, the policy stops the ingress
traffic from outside the cluster:

```yaml
server:
  networkPolicy:
    from:
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: ingress-nginx
```

Also name the agents that you run yourself and the tools in the cluster.
With `fleet.actuator=kubernetes`, the managed agents can reach the API port.

## Metrics and Prometheus

`/metrics` has no authentication. Its labels hold tenant names, workflow names
and other names that tenants choose. By default the chart keeps it off the
API port:

- The server starts with `--metrics-bind 0.0.0.0:9090`. It serves `/metrics`
  only on port 9090, and `:8080/metrics` answers 404.
- The ClusterIP Service `<fullname>-metrics` exposes port 9090. The API
  Service and the Ingress do not.
- The NetworkPolicy of the server pods opens port 9090 only to the peers in
  `metrics.networkPolicy.from`. The list is empty by default, so no pod can
  reach the metrics port until you name your Prometheus. The API port
  follows `server.networkPolicy` (see [Network policies](#network-policies)).

### Let Prometheus scrape

Name the pods that can scrape. If you run the Prometheus operator, turn on
the `ServiceMonitor`:

```yaml
metrics:
  networkPolicy:
    from:
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: monitoring
        podSelector:
          matchLabels:
            app.kubernetes.io/name: prometheus
serviceMonitor:
  enabled: true
```

The `ServiceMonitor` selects the Service `<fullname>-metrics`, port
`metrics`, path `/metrics`, every 30 seconds. Without the Prometheus
operator, point a scrape job at
`<fullname>-metrics.<namespace>.svc:9090/metrics`.

With `compiler.enabled=true`, the compiler pods get the same setup, with the
Service `<fullname>-compiler-metrics` and a second `ServiceMonitor`.

The agents that the actuator makes cannot reach port 9090: their own
NetworkPolicy allows egress only to DNS and to the API port. On a CNI that
does not enforce NetworkPolicy, each pod in the cluster can reach the metrics
port.

`metrics.enabled=false` puts `/metrics` back on port 8080. Each client that
can reach the API, the agents of each tenant too, can then read it. Add
Prometheus to `server.networkPolicy.from`.

## The compiler and Python dependencies

With `compiler.enabled=true`, the chart's compiler vendors the dependencies of
a Python package from its `compiler.python.*` values. By default it
downloads the wheels from PyPI. See
[Python packages](../running-the-compiler/#python-packages-vendoring-dependencies).

## Fleet actuator (Kubernetes) + RBAC

The server can make and scale a pool of `cloacina-agent` workloads for each
tenant, so that you do not run agents yourself. On Kubernetes this is the
**Kubernetes fleet actuator**. `fleet.actuator` is `none` by default. With
`none`, the chart renders no ServiceAccount, no RBAC and no actuator
environment. An install with `none` sets `fleet.externalAgents=true` or
`server.singleTrust=true` ([Where tenant tasks run](#where-tenant-tasks-run)).
The chart does not offer the Docker actuator: it is for development only.

### Turn it on

```sh
helm upgrade --install cloacina \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z \
  --reuse-values \
  --set fleet.actuator=kubernetes
```

With `fleet.actuator=kubernetes`, the chart:

1. Renders the ServiceAccount and the least-privilege RBAC below, and runs the
   server pod as that ServiceAccount.
2. Gives the actuator environment to the container. `fleet.agentImage` sets
   the agent image, and `fleet.agentServerUrl` the URL of the server for the
   agents (default: the Service of this release).
3. Renders the hardening of the agent pods and the NetworkPolicy of each
   tenant.

The other `fleet.*` values set the drain time, the log format and the
resources of the agent pods. See the
[chart README](https://github.com/colliery-io/cloacina/blob/main/charts/cloacina-server/README.md).

### Tenant namespaces

The actuator gives each tenant its **own** namespace, `cloacina-tenant-<t>`.
The value `fleet.namespacePrefix` sets the first part of the name. It changes the tenant name into a DNS-1123 label. In the namespace, the
actuator manages one Deployment for each
[agent pool](../../../explanation/service/execution-agent-fleet/#agent-pools)
and one Secret with the agent key. The pool `default` is the Deployment
`cloacina-agent`. Another pool is `cloacina-agent-<pool>`. To scale a pool,
the actuator patches the `replicas` of its Deployment. The namespace is the
boundary between tenants: the actuator only changes the namespace of the
tenant that asks.

`fleet.agentImage` and `fleet.agentResources` are the server-wide defaults.
The settings of a pool override them: see
[Size the agents: pools](../deploy-an-execution-agent-fleet/#size-the-agents-pools).
A changed setting rolls the Deployment of the pool.

### Two deployments in one cluster

A tenant namespace belongs to one deployment. Its label
`cloacina.deployment` names the database of that deployment: the system
identifier of the PostgreSQL cluster and the OID of the database. All replicas
of a server have the same value, and each one logs it at start. A server
changes nothing in a namespace with a different value. The agents, the builds
and the agent key of the other deployment stay as they are.

Each deployment has the tenant `public`. So the second deployment in a cluster
needs its own prefix. Set it at the install, and use a different release name:

```sh
helm install cloacina-staging \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z \
  --namespace cloacina-staging --create-namespace \
  --set fleet.actuator=kubernetes \
  --set fleet.namespacePrefix=staging-tenant-
```

The ClusterRole has the name of the release. Helm refuses a second release of
the same name in a different namespace.

With a different prefix, the server uses only a namespace that a Cloacina
server made. It does not add its default-deny NetworkPolicy to a namespace of
a different program.

When a different deployment has the namespace of a tenant:

- the server starts no agent and no build for that tenant. The packages of the
  tenant stay `pending`;
- `problems` of each pool of the tenant gives the reason and the command that
  corrects it (`cloacinactl tenant pool get`). The server also logs it;
- a delete of the tenant completes, and leaves the namespace as it is.

After a change of the prefix, the server makes new namespaces. It does not
stop the agents in the old namespaces, and does not copy the Secrets that you
made there. Remove the old namespaces with `kubectl delete namespace`.

A server of version 0.15.0 or earlier writes no label. At its first pass, a
later server puts its label on each namespace of its tenants, and does not
restart the agents. It leaves a namespace alone when the agent key or the
build Jobs in it belong to a different database. Two deployments that already
share a namespace both have agent keys in turn, so the first server to
make its pass can take it. Before such an upgrade, give one of them its own prefix.

A database that you restore from a dump, or upgrade with `pg_upgrade`, gets a
new value. See
[Take the tenant namespaces back](../backup-and-restore/#take-the-tenant-namespaces-back).

A copy of the PostgreSQL data folder, or a server from a snapshot of a cloud
disk, keeps the value. The label cannot tell such a copy from the original:
give the copy its own prefix.

### The RBAC that the chart grants

`fleet.actuator=kubernetes` renders a `ServiceAccount`, a `ClusterRole` and a
`ClusterRoleBinding`. It is a ClusterRole, not a Role in one namespace,
because the creation of tenant namespaces is a cluster-scoped operation. There
is **no** cluster-admin and **no** wildcard verb or resource. The table lists
each rule:

| API group | Resource | Verbs | Why |
|---|---|---|---|
| (core) | `namespaces` | `create`, `get`, `patch` | Make the namespace of each tenant, read its label `cloacina.deployment`, and write that label. Without `get`, the server does not start. No `list` or `delete`. |
| `apps` | `deployments` | `create`, `delete`, `get`, `patch` | Make sure that the agent Deployment of each pool exists (server-side apply), and `patch` its replica count to scale it. `get` reads the count of ready replicas, the ID of the agent key that the pod template names, and the rollout status. The actuator waits for the rollout before it revokes a replaced agent key. `delete` removes, by name, the Deployment of a pool that an admin removes, after the server checked that the pool has no agents. A deprovision of a tenant still scales to zero. No `list`. |
| (core) | `serviceaccounts` | `create`, `patch` | Make sure that the ServiceAccount that a pool names exists, with the annotations of the pool (server-side apply). No `get`, `list` or `delete`: the ServiceAccount stays when its pool goes. |
| (core) | `secrets` | `create`, `patch` | Make sure that the agent-key Secret of each tenant exists (server-side apply). The pods get it as `CLOACINA_API_KEY`. The actuator uses its known name, with no `get`, `list`, `update` or `delete`. |
| `networking.k8s.io` | `networkpolicies` | `create`, `delete`, `patch` | Make sure that the agent NetworkPolicy of each tenant and the NetworkPolicy of each pool exist (server-side apply). `delete` removes the policy of a removed pool, by name. The chart grants it whenever `fleet.actuator=kubernetes`, so a later change of `fleet.networkPolicy.enabled` needs no RBAC change. No `get` or `list`. |
| (core) | `persistentvolumeclaims` | `create`, `delete`, `get` | The cache claim `cloacina-compiler-cache` of the compiler of a tenant. `get` checks if it exists. The actuator makes it one time, and deletes it with the tenant. No `patch`: the actuator never changes a claim that exists. No `list` or `update`. |
| (core) | `pods` | `list`, `patch` | Before a pool loses agents, the actuator lists the agent pods of the pool by their app label. It sets `controller.kubernetes.io/pod-deletion-cost` on them, so that the ReplicaSet deletes the pods of idle agents first. No `get` or `delete`: the ReplicaSet deletes the pod when the replica count goes down. |

Without the `pods` rule (a ClusterRole from an older chart), the actuator
cannot select which pod goes. A pool with a busy agent then keeps its pods. A
pool with no busy agent scales down as before.

The ClusterRole applies to the full cluster. So the `serviceaccounts` and
`secrets` rules let the server write ServiceAccounts and Secrets in any
namespace. The actuator writes only in tenant namespaces.

### Hardened agent pods + NetworkPolicy

The actuator hardens the agent pods that it makes, so that they pass a
PodSecurity **`restricted`** cluster. By default it also isolates the network
of each tenant namespace. This is **defense in depth**: the access checks of
the server stay the real boundary between tenants. None of the hardening
makes a check of the server weaker.

- **`securityContext`.** The pods run as uid and gid `10001` (the user of the
  agent image), not as root, with `seccompProfile: RuntimeDefault`. The
  containers drop all capabilities, prevent privilege escalation, and use a
  `readOnlyRootFilesystem`. The agent writes to `$HOME` (the unpacked
  `workflow/` and `vendor/` tree, and the cache of compiled libraries) and to
  `/tmp`. Both are `emptyDir` volumes.
- **No ServiceAccount token.** The pods set
  `automountServiceAccountToken: false`. The agent never calls the Kubernetes
  API.
- **Resources.** The requests and limits come from `fleet.agentResources`.
  The defaults include the embedded CPython interpreter (PyO3) of the agent.
  For heavy vendored dependencies, increase
  `fleet.agentResources.limits.memory`.
- **No probes.** The agent is a WebSocket client with no health endpoint, so
  the pods have no kubelet probe. The server tracks liveness with heartbeats
  and eviction.
- **NetworkPolicy** (`fleet.networkPolicy.enabled`, on by default). For each
  tenant namespace, the policy **denies all ingress**. It **allows egress
  only** to cluster DNS (UDP and TCP 53 in `fleet.networkPolicy.dnsNamespace`)
  and to the `cloacina-server` pods on the server port. The chart renders
  `CLOACINA_SERVER_NAMESPACE` and `CLOACINA_SERVER_POD_SELECTOR`, so that the
  actuator finds the server.
- **More egress for each pool.** The NetworkPolicy
  `cloacina-agent-pool-<pool>` allows the CIDR blocks of the `extra_egress`
  setting of the pool (for object storage, a catalog, a cloud API).

> **Restricted clusters.** The agent pods pass `restricted`, so you can label
> tenant namespaces `pod-security.kubernetes.io/enforce: restricted`.

### Builds for each tenant

With `fleet.actuator=kubernetes`, the server builds the packages of each
tenant, `public` included (`fleet.compiler.enabled`, default `true`). The
chart then does not render its own compiler. For each build, the server
starts a Job `cloacina-build-<package id>` in the namespace of the tenant.
The Job runs `cloacina-compiler --build-id <package id>` and ends. At most 4
builds of one tenant run at a time, and `fleet.compiler.maxBuilds` (default
16) in the cluster. The server also writes, in the namespace of the tenant:

- the Secret `cloacina-compiler-db`, with the URL of the build role, the
  [builder key](../security/manage-builder-keys/) of the tenant and the public
  keys of its trusted authors;
- the PersistentVolumeClaim `cloacina-compiler-cache` (with
  `fleet.compiler.cache.kind=volume`, the default, and `hardened`);
- the NetworkPolicy `cloacina-compiler` (with `fleet.networkPolicy.enabled`).

The ClusterRole of the server needs `create`, `delete`, `get` and `list` on
`batch/jobs`. The chart gives them. The Job uses `podFailurePolicy`, so the
cluster must be Kubernetes 1.26 or later.

The `fleet.compiler.*` values set the image, the cargo flags, the caps, the
resources, the cache, the egress and the Python settings. With
`database.url` or `databaseUrlSecretRef`, the host in the URL must resolve
from the tenant namespaces. With `postgresql.enabled`, the chart gives the
full Service name. For the build rules, the pod, the build role and an
install with no route to a registry, see
[Compilers the server makes](../running-the-compiler/#compilers-the-server-makes).

### Fail-closed guard

`CLOACINA_FLEET_ACTUATOR=kubernetes` needs a server in the cluster
(`KUBERNETES_SERVICE_HOST`, or a ServiceAccount token mount). Otherwise the
server refuses to start. A chart install meets this condition.

## High availability (many replicas)

You can run the server with `replicaCount > 1`, with **no session affinity**:

- A PostgreSQL advisory lock selects the leader of the reconciler and the
  autoscaler.
- WebSocket tickets, the agent roster, the one-time secret keys of the
  agents and OIDC login flows are in PostgreSQL. So any request or heartbeat
  can go to any replica.
- Work packets go through the durable delivery outbox to the replica that
  holds the socket of the recipient.
- Readiness (`/ready`) checks only the health of the platform (the database
  and the Python runtime). A crashed computation graph does not remove a
  replica from the load balancer. `GET /v1/health/graphs` shows it.

See [Horizontal Scaling](../../../explanation/service/horizontal-scaling/)
for the state that stays on one replica. With `replicaCount > 1`, the chart
renders a PodDisruptionBudget (`minAvailable: 1`). With no `affinity`
value, it renders a soft pod anti-affinity.

```sh
helm upgrade --install cloacina \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z --reuse-values \
  --set replicaCount=3
```

> **No HorizontalPodAutoscaler.** The chart has none. The autoscaler of the
> server scales the agent pools. It sees the waiting work of the pools of each
> tenant and what that work requests. The CPU and memory metrics of an HPA
> cannot show this. Set the server *replica* count yourself (or with your own
> policy) for HTTP capacity and availability.

## Upgrades

Before you upgrade, read the upgrade notes of each release in the
[changelog](https://github.com/colliery-io/cloacina/blob/main/CHANGELOG.md).
The upgrade from 0.12 to 0.13.0 cannot roll: follow
[The upgrade from 0.12 to 0.13.0](#the-upgrade-from-012-to-0130). From
0.13.0 on, a minor upgrade rolls:

```sh
helm upgrade cloacina \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z \
  --reuse-values
```

The Deployment uses `RollingUpdate` with `maxSurge=1` and
`maxUnavailable=0`. The old pod serves until the new pod is healthy.

- The new container runs the database migrations at start: first for the
  `public` schema, then for each tenant schema.
- The startup probe gives the new pod up to 5 minutes (60 × 5 s) to start.
- Pods that start together run the migrations one time. The migrations run
  under a PostgreSQL advisory lock, and a pod that waited for the lock finds
  nothing to do.
- If the server cannot migrate a tenant schema, the new pod logs the name of
  the tenant and exits. The old pod continues to serve.
- If you create a tenant through the old pod while the new pod runs, the new
  pod migrates it when it first opens that tenant.

The old pod continues to work on the schema that the new pod migrated. Each
migration of a minor keeps the server of the previous minor working. A server
on a schema exactly one minor ahead of it starts with no migration. A server
more than one minor behind the schema refuses to start and names both
releases ([The database schema](../../../reference/compatibility-promise/#the-database-schema)).

Before the upgrade, stop the compilers and stop package uploads. Start them
again when each server pod runs the new version. A compiler runs no
migration. If it starts before the server has migrated, it waits for the
server, up to 10 minutes.

### The upgrade from 0.12 to 0.13.0

At its first start, 0.13.0 moves the global tables into the schema
`cloacina_global`, and a 0.12 server cannot run on that layout
([why](../../../reference/compatibility-promise/#the-upgrade-to-0130-is-a-full-stop)).
So no 0.12 server or compiler may run while 0.13.0 starts. The service is
down from step 2 to step 5. Rollback is the restore of the backup of step 3.

The commands use the release `cloacina` in the namespace `cloacina`. The
chart names its Deployments after the release:

| Deployment | Name for the release `cloacina` |
|---|---|
| server | `cloacina-cloacina-server` (`<release>-cloacina-server`) |
| the chart's compiler (`compiler.enabled=true`) | `cloacina-cloacina-server-compiler` |
| bundled PostgreSQL (`postgresql.enabled=true`) | `cloacina-postgresql` |

1. **Write the values of 0.13.0.** Start from the values of the 0.12
   release:

   ```sh
   helm -n cloacina get values cloacina -o yaml > values-0.12.yaml
   cp values-0.12.yaml values-0.13.yaml
   ```

   In `values-0.13.yaml`, set these:

   - **Where tenant tasks run.** The 0.13.0 chart fails at render with the
     0.12 values until you set one of these
     ([Where tenant tasks run](#where-tenant-tasks-run)):

     | With 0.12 you had | Set |
     |---|---|
     | `fleet.actuator: kubernetes` | nothing more: the server makes the agents |
     | agents that you run, for example with the `cloacina-agent` chart | `fleet.externalAgents: true` |
     | no agents: tasks ran in the server process | `server.singleTrust: true`, or run agents and set `fleet.externalAgents: true` |

   - **Images.** Remove a pin of `image.tag` or `compiler.image.tag` to
     0.12.0: the chart then takes 0.13.0. With `fleet.actuator: kubernetes`,
     set `fleet.agentImage: ghcr.io/colliery-io/cloacina-agent:0.13.0`.
   - **Network policies.** The 0.13.0 chart closes the API port, the
     compiler port, the metrics port and the bundled PostgreSQL. List the
     ingress controller, the agents that you run, your tools and Prometheus
     in `server.networkPolicy.from`, `metrics.networkPolicy.from`,
     `compiler.networkPolicy.from` and `postgresql.networkPolicy.from`
     ([Network policies](#network-policies)).
   - **The bundled PostgreSQL password.** Nothing to set: the chart keeps
     the password in the Secret `cloacina-postgresql`.

   Check that the values render:

   ```sh
   helm template cloacina oci://ghcr.io/colliery-io/charts/cloacina-server \
     --version 0.13.0 -n cloacina -f values-0.13.yaml > /dev/null
   ```

2. **Stop package uploads, then stop each server and compiler.** Tell the
   teams to upload no package until step 6. Scale the server and the
   chart's compiler to zero:

   ```sh
   kubectl -n cloacina scale deployment/cloacina-cloacina-server --replicas=0
   kubectl -n cloacina scale deployment/cloacina-cloacina-server-compiler --replicas=0
   ```

   Also scale to zero each compiler that you run yourself, for example a
   compiler for each tenant with `--tenant-schema`. List the compilers
   that the server's actuator made in the tenant namespaces (a 0.12 server
   makes none), and scale each one to zero:

   ```sh
   kubectl get deployments --all-namespaces --field-selector metadata.name=cloacina-compiler
   kubectl -n cloacina-tenant-<tenant> scale deployment/cloacina-compiler --replicas=0
   ```

   Wait until no server or compiler pod of the release runs:

   ```sh
   kubectl -n cloacina wait --for=delete pod \
     -l app.kubernetes.io/name=cloacina-server,app.kubernetes.io/instance=cloacina \
     --timeout=5m
   ```

   Leave the agents up. Step 7 gives them keys of the role `agent` and the
   0.13.0 image.

3. **Back up the database.** With your own PostgreSQL:

   ```sh
   pg_dump -Fc --dbname="$DATABASE_URL" --file=cloacina-pre-0.13.0.dump
   ```

   With the bundled PostgreSQL:

   ```sh
   kubectl -n cloacina exec deploy/cloacina-postgresql -- \
     pg_dump -Fc -U cloacina -d cloacina > cloacina-pre-0.13.0.dump
   ```

   Keep `values-0.12.yaml` with the backup.

4. **Upgrade the chart to 0.13.0**, with the compiler kept at zero:

   ```sh
   helm -n cloacina upgrade cloacina oci://ghcr.io/colliery-io/charts/cloacina-server \
     --version 0.13.0 -f values-0.13.yaml \
     --set compiler.replicaCount=0 \
     --wait --timeout 15m
   ```

   Do not use `--reuse-values`: it keeps the defaults of the 0.12 chart. The
   upgrade
   starts `replicaCount` server pods of 0.13.0 together. The pod that takes
   the migration lock first moves the global tables and runs the
   migrations. The other pods wait for the lock and find nothing to do. The
   startup probe gives a pod 5 minutes (60 × 5 s). On a large database, give
   the first start more time with
   `--set startupProbe.failureThreshold=180` (15 minutes).

5. **Wait for the first start.** The server Deployment is ready when each
   pod has finished its start:

   ```sh
   kubectl -n cloacina rollout status deployment/cloacina-cloacina-server --timeout=15m
   ```

   The log of the server pods shows the move and the migrations:

   ```sh
   kubectl -n cloacina logs --tail=-1 --prefix \
     -l app.kubernetes.io/instance=cloacina,app.kubernetes.io/component=server \
     | grep -E "global tables moved to cloacina_global|tenant schema migrations checked"
   ```

   If a pod logs `tenant schema not migrated`, it names the tenant and
   exits. Fix that schema, or restore the backup.

6. **Start the compilers again.** Run the command of step 4 without
   `--set compiler.replicaCount=0`:

   ```sh
   helm -n cloacina upgrade cloacina oci://ghcr.io/colliery-io/charts/cloacina-server \
     --version 0.13.0 -f values-0.13.yaml --wait --timeout 15m
   ```

   Scale the compilers that you run yourself back up, on the 0.13.0
   compiler image. With `fleet.actuator: kubernetes`, the server makes a
   compiler for each tenant itself, and the chart renders no compiler of
   its own ([A compiler for each tenant](#a-compiler-for-each-tenant)).
   Package uploads can start again. List the Rust packages that need a new
   build for plugin interface 9:

   ```sh
   cloacinactl package list --needs-new-build --all-tenants
   ```

7. **Upgrade the agents.** 0.13.0 accepts an agent only on a key of the
   role `agent`. 0.12 has no such role: its actuator gave each agent a key
   of the role `read`.

   With `fleet.actuator: kubernetes`, the server makes a new key for each
   pool and rolls its pods to `fleet.agentImage` at its first reconcile.

   For each tenant whose agents you run with the `cloacina-agent` chart:

   1. Make a key of the role `agent` and put it in the agents' Secret:

      ```sh
      cloacinactl --tenant <tenant> key create <tenant>-agents --role agent
      kubectl -n <agent-namespace> create secret generic <agent-key-secret> \
        --from-literal=api-key=<the key> --dry-run=client -o yaml | kubectl apply -f -
      ```

   2. Write the values of the release to a file, and remove a pin of
      `image.tag` to 0.12.0 from it:

      ```sh
      helm -n <agent-namespace> get values <agent-release> -o yaml > agent-values.yaml
      ```

   3. Upgrade the release with that file. Do not use `--reuse-values`: it
      keeps the defaults of the 0.12 chart.

      ```sh
      helm -n <agent-namespace> upgrade <agent-release> \
        oci://ghcr.io/colliery-io/charts/cloacina-agent \
        --version 0.13.0 -f agent-values.yaml
      ```

## Uninstall

:::caution
With `postgresql.enabled=true`, `helm uninstall` also deletes the PVC of the
bundled PostgreSQL, and its data. Make a backup first.
:::

```sh
helm uninstall cloacina
```

## See also

- [Deploying the API Server](../deploying-the-api-server/): the configuration
  of the server binary (authentication, signatures, tenants).
- [Production Deployment](../production-deployment/): scale and harden the
  server.
