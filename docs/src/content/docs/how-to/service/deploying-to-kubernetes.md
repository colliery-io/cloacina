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
and a PVC for the official `docker.io/library/postgres` image.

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

- **Poll triggers.** The polls of a poll trigger run on an agent of its
  tenant. With `fleet.actuator=kubernetes`, the server keeps one agent for a
  tenant with a poll trigger. With `fleet.externalAgents=true`, keep one agent
  of each such tenant running. See
  [Poll triggers on agents](../../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents).
- **Python poll accumulators.** The poll function of a Python poll accumulator
  also runs on an agent of its tenant. A tenant with one keeps one agent in
  the same way. See
  [Polling accumulators on agents](../../../explanation/service/execution-agent-fleet/#polling-accumulators-on-agents).
- **Packages that do not load.** Some packages run code in the process that
  loads them: a stream accumulator on a native provider, a Python stream
  accumulator, or a poll accumulator in a Rust package. Such a package does
  not load. Its `build_status` is `failed`, and `build_error` names the cause.
- **Packages that load.** Python reactors and graphs with other accumulators
  load, and their firings run on agents. A native provider that only a
  constructor-node task uses loads: the task runs on an agent.

`server.singleTrust=true` is for a server where you trust each tenant as much
as the server: one team, or one person. The code of each tenant can then
reach the database, the secrets key and the data of the other tenants. The
chart gives `--single-trust`, and the server logs a warning at start.

### Upgrade from a chart with no single-trust setting

Before this setting, a chart install ran each task in the server process
(`fleet.actuator=none`, no executor set). After the upgrade:

- `helm upgrade` with the old values fails at render until you set one of the
  three values above.
- To keep tasks in the server, set `server.singleTrust=true`. Nothing else
  changes.
- To move tasks to agents, set `fleet.actuator=kubernetes`, or run agents and
  set `fleet.externalAgents=true`. Upgrade the compiler with the server. The
  server loads a package only after its compiler has stored the metadata
  document of the package. The compiler describes the earlier packages itself
  ([Running the Compiler](../running-the-compiler/)). Until then the
  workflow detail gives `not_loaded_reason`.
- Without single trust, the server refuses a package with code that would run
  in the server (the list above) at its first load. The package then gets
  `build_status` `failed`. The refusal stays when the setting changes. To load
  such a package with single trust after a refusal, publish a new version of
  it. To keep such packages in service, set `server.singleTrust=true` before
  the upgrade.
- An earlier compiler may have described a package. Until a new compiler
  describes it again, that document keeps a stricter rule: any bundled native
  provider and any Python reactor, graph or accumulator make the server
  refuse the package. Upgrade the compiler first, so that its pass describes
  the packages again before the server loads them.
- A package with a poll trigger loads and polls on the agents of the tenant.
  If the server of the previous release refused the package for its poll
  trigger, the refusal stays: publish a new version of it.
- With `CLOACINA_DEFAULT_EXECUTOR=default` in `server.extraEnv`, the server
  does not start without `server.singleTrust=true`.

## Pin the bootstrap API key

By default, `cloacina-server` makes a random platform admin API key at its
first start. It writes the key to `/home/cloacina/.cloacina/bootstrap-key` in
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

The chart closes its ports by default. The policies need a CNI that enforces
NetworkPolicy.

| Value | Default | Effect |
|------|---------|--------|
| `server.networkPolicy.enabled` | `true` | Only these can reach the API port (8080): the server pods, the agents of the tenant namespaces (with `fleet.actuator=kubernetes`) and `server.networkPolicy.from`. `false`: open to all sources |
| `server.networkPolicy.from` | `[]` | NetworkPolicy peers that can reach the API port: the ingress controller or gateway, agents that you run, tools |
| `compiler.networkPolicy.from` | `[]` | Peers that can reach the port of the chart's compiler (9000, `/health` and `/v1/status`). Empty: none. Used with `server.networkPolicy.enabled` |
| `postgresql.networkPolicy.enabled` | `true` | Only these can reach the bundled PostgreSQL (5432): the server pods, the chart's compiler, the tenant compilers and `postgresql.networkPolicy.from` |
| `postgresql.networkPolicy.from` | `[]` | More peers that can reach the bundled PostgreSQL |
| `postgresql.auth.password` | `""` | Empty: a generated password, kept in the Secret `<release>-postgresql` across upgrades |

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

### Upgrade to closed network policies

If your CNI enforces NetworkPolicy, and other pods reached the API port
before, set these values before the upgrade:

- `server.networkPolicy.from`: the ingress controller or gateway, agents from
  the `cloacina-agent` chart or agents that you run, tools in the cluster;
- `compiler.networkPolicy.from`: a reader of the compiler's `/v1/status`;
- `postgresql.networkPolicy.from`: other clients of the bundled PostgreSQL;
- or `server.networkPolicy.enabled=false` and
  `postgresql.networkPolicy.enabled=false` to keep the ports open.

The bundled PostgreSQL keeps its password: the chart reads it from its
Secret. The policies do not change `kubectl port-forward`.

## Probes, signatures and tenants

| Value | Default | Effect |
|------|---------|--------|
| `livenessProbe`, `readinessProbe`, `startupProbe` | `/health` (liveness and startup) and `/ready` (readiness), HTTP | Change each probe; set it to `null` to remove it |
| `server.requireSignatures` | `false` | Refuse unsigned packages |
| `server.verificationOrgId` | `""` | A server-wide trusted organization UUID (optional); a key in it is trusted for each tenant |
| `server.tenantRunnerCacheSize` | `256` | Warning limit on tenant `DefaultRunner` instances; the server stops no runner at the limit |
| `retention.runHistoryDays` | `0` | Days to keep a finished execution; `0` keeps run history for ever. See [Run history retention](../production-deployment/#run-history-retention) |
| `fleetTaskTimeLimits.defaultSeconds` / `.maxSeconds` | `300` / `86400` | Time limits of fleet tasks |
| `alertWebhook.url`, `alertWebhook.secretRef` | `""` | The alert webhook, and its signing secret from a Secret. See [Alert on a Failed Run](../alert-on-a-failed-run/) |
| `context.warnBytes` | `1048576` | Size in bytes above which the server logs a warning for a task context and counts it (`0` = off) |
| `context.maxBytes` | `16777216` | Largest size in bytes of a task context; a task with a larger context fails, with no retry (`0` = off) |

See `values.yaml` for all values.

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

With `compiler.enabled=true`, the compiler pods get the same setup:

- `--metrics-bind` on `metrics.port`;
- the Service `<fullname>-compiler-metrics` (port `cmp-metrics`);
- a second `ServiceMonitor`, `<fullname>-compiler`;
- a NetworkPolicy that opens the bind port of the compiler only to
  `compiler.networkPolicy.from`, and the metrics port only to
  `metrics.networkPolicy.from`.

| Value | Default | Effect |
|------|---------|--------|
| `metrics.enabled` | `true` | Starts the server (and the compiler, when enabled) with `--metrics-bind 0.0.0.0:<port>`. Adds the container port and the ClusterIP metrics Service. `:8080/metrics` answers 404 |
| `metrics.port` | `9090` | Port of the metrics listener |
| `metrics.networkPolicy.enabled` | `true` | Only `from` can reach the metrics port of the server pods (and the compiler pods). Used with `metrics.enabled=true`. `false`: open to all sources. Needs a CNI that enforces NetworkPolicy |
| `metrics.networkPolicy.from` | `[]` | NetworkPolicy peers that can reach the metrics port. Empty: none |
| `serviceMonitor.enabled` | `false` | Adds a `ServiceMonitor` for the metrics Service |

### Who can reach the metrics port

- The agents that the fleet actuator makes run in namespaces with the name
  `cloacina-tenant-<tenant>` and the label `cloacina.managed: "true"`. Their
  own NetworkPolicy (`fleet.networkPolicy.enabled`, on by default) allows
  egress only to cluster DNS and to the server pods on the API port. Port 9090
  is not in that list.
- The server NetworkPolicy closes port 9090 to each pod that is not in
  `from`. This includes agents from the `cloacina-agent` chart, agents in a
  cluster with `fleet.networkPolicy.enabled=false`, and all other workloads.
- Both policies need a CNI that enforces NetworkPolicy. On a CNI that does
  not, each pod in the cluster can reach the metrics port. The API port still
  answers 404 for `/metrics`.

### `/metrics` on the API port

`metrics.enabled=false` puts `/metrics` back on port 8080. Each client that
can reach the API can then read it, the agents of each tenant too. The chart
then renders no metrics Service and no metrics rule in the NetworkPolicy. The
`ServiceMonitor` scrapes the API Service on port `http`, so add Prometheus to
`server.networkPolicy.from`.

### Upgrade from a chart with `metrics.enabled=false`

- Scrape `<fullname>-metrics:9090/metrics`, not `<fullname>:8080/metrics`. A
  scrape of the API port gets 404.
- With `serviceMonitor.enabled=true`, the upgrade moves the `ServiceMonitor`
  to the metrics Service.
- Add the Prometheus pods to `metrics.networkPolicy.from`. Until you do, the
  NetworkPolicy refuses the scrape.
- The server image must have `--metrics-bind`: a release after 0.12.0. With an
  older image, set `metrics.enabled=false`.

## The compiler and Python dependencies

With `compiler.enabled=true`, the chart's compiler vendors the dependencies of
a Python package that has a `requirements.lock` and no `vendor/` folder. Its
image must hold `uv`. By default it downloads the wheels from PyPI, for
`aarch64-linux` and `x86_64-linux` and Python 3.11.

| Value | Default | Effect |
|------|---------|--------|
| `compiler.python.platforms` | `[]` | The platforms to vendor for (`--python-platform`). Empty: `aarch64-linux` and `x86_64-linux` |
| `compiler.python.version` | `""` | The Python of the wheels (`--python-version`). Empty: `3.11` |
| `compiler.python.indexUrl` | `""` | The package index (`CLOACINA_COMPILER_PYTHON_INDEX_URL`). Empty: PyPI. For a URL with a password, set the variable from a Secret in `compiler.extraEnv` |
| `compiler.python.wheelDir` | `""` | A folder of wheel files in the compiler image (`--python-wheel-dir`): one more source next to the index, or the only source with `offline` |
| `compiler.python.offline` | `false` | No network for Python builds (`--python-offline`). Needs `wheelDir`, or a `uv` cache in the image |
| `compiler.python.uvCacheDir` | `/tmp/uv-cache` | The cache folder of `uv` (`--python-uv-cache-dir`), on the `/tmp` volume of the pod |

[Running the Compiler](../running-the-compiler/#python-packages-vendoring-dependencies)
gives the recipe for a compiler image that carries its wheels, and tells you
what the compiler downloads.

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
2. Gives the actuator environment to the container:
   `CLOACINA_FLEET_ACTUATOR=kubernetes`, `CLOACINA_AGENT_IMAGE` (from
   `fleet.agentImage`, default `ghcr.io/colliery-io/cloacina-agent:latest`),
   and `CLOACINA_AGENT_SERVER_URL` (from `fleet.agentServerUrl`; by default
   the DNS name of the Service of this release in the cluster).
3. Renders the hardening of the agent pods and the values of the NetworkPolicy
   of each tenant (see
   [Hardened agent pods and NetworkPolicy](#hardened-agent-pods--networkpolicy)).

| Value | Default | Effect |
|------|---------|--------|
| `fleet.actuator` | `none` | `none` (off) or `kubernetes`. |
| `fleet.externalAgents` | `false` | `true`: you run the agents; the chart renders with `fleet.actuator=none`. |
| `server.singleTrust` | `false` | `true`: tenant code runs in the server process (`--single-trust`). |
| `fleet.agentImage` | `ghcr.io/colliery-io/cloacina-agent:latest` | The agent image that the actuator runs for each tenant. |
| `fleet.agentServerUrl` | `""` (the DNS name of the Service) | The URL that the agents get as `CLOACINA_SERVER`. |
| `fleet.agentDrainSeconds` | `""` | Seconds that a managed agent drains on SIGTERM. The chart gives it to the server as `CLOACINA_AGENT_DRAIN_SECONDS` when it is set. The grace period of the agent pods is this value plus 15. A change rolls the agent pods one time. |
| `fleet.agentLogFormat` | `text` | Format of the log lines of the agents: `text` or `json`. When it is not `text`, the chart gives it to the server as `CLOACINA_AGENT_LOG_FORMAT`, and the actuator sets the same variable on each agent pod. See [Find a Task's Logs](../find-a-tasks-logs/#json-log-lines). |
| `fleet.graphFirings` | `inline` | Where an agent runs a computation-graph firing: `inline` (in the agent process) or `worker` (in a worker process). The chart gives it to the server as `CLOACINA_FLEET_GRAPH_FIRINGS`. |
| `fleet.serviceAccount.name` | `""` (`<fullname>-fleet`) | The name of the fleet ServiceAccount. |
| `fleet.serviceAccount.annotations` | `{}` | Annotations on that ServiceAccount (for example IRSA or Workload Identity). |
| `fleet.agentResources` | requests `250m`/`256Mi`, limits `1`/`1Gi` | Resource requests and limits of each agent pod (given as `CLOACINA_AGENT_*`). |
| `fleet.networkPolicy.enabled` | `true` | Install the agent NetworkPolicy of each tenant (no ingress; egress to DNS and the server only). |
| `fleet.networkPolicy.dnsNamespace` | `kube-system` | The namespace that the policy allows port 53 egress to. |

### Tenant namespaces

The actuator gives each tenant its **own** namespace, `cloacina-tenant-<t>`.
It changes the tenant name into a DNS-1123 label. In the namespace, the
actuator manages one Deployment for each
[agent pool](../../../explanation/service/execution-agent-fleet/#agent-pools)
and one Secret with the agent key. The pool `default` is the Deployment
`cloacina-agent`. Another pool is `cloacina-agent-<pool>`. To scale a pool,
the actuator patches the `replicas` of its Deployment. The namespace is the
boundary between tenants: the actuator only changes the namespace of the
tenant that asks.

`fleet.agentImage` and `fleet.agentResources` are the server-wide defaults.
The settings of a pool override them for that pool. A pool can set:

- resources, max concurrency and image;
- a ServiceAccount with annotations;
- pod labels and annotations, and the `automountServiceAccountToken` switch
  (for a cloud workload identity; see
  [Give a pool a cloud identity](../deploy-an-execution-agent-fleet/#give-a-pool-a-cloud-identity));
- more egress rules.

A platform admin sets them through the
[pool API](../../../reference/http-api/#agent-pools) or
`cloacinactl tenant pool set`. See
[Size the agents: pools](../deploy-an-execution-agent-fleet/#size-the-agents-pools).
The actuator applies them at its next tick, and a changed setting rolls the
Deployment of the pool. An upgrade to a version with pools does not roll the
Deployment that exists: with no settings, the manifest does not change.

### The RBAC that the chart grants

`fleet.actuator=kubernetes` renders a `ServiceAccount`, a `ClusterRole` and a
`ClusterRoleBinding`. It is a ClusterRole, not a Role in one namespace,
because the creation of tenant namespaces is a cluster-scoped operation. There
is **no** cluster-admin and **no** wildcard verb or resource. The table lists
each rule:

| API group | Resource | Verbs | Why |
|---|---|---|---|
| (core) | `namespaces` | `create`, `patch` | Make sure that the namespace of each tenant exists, with server-side apply (one create-or-update call, authorized as `create` and `patch`). No `get`, `list` or `delete`. |
| `apps` | `deployments` | `create`, `delete`, `get`, `patch` | Make sure that the agent Deployment of each pool exists (server-side apply), and `patch` its replica count to scale it. `get` reads the count of ready replicas, the ID of the agent key that the pod template names, and the rollout status. The actuator waits for the rollout before it revokes a replaced agent key. `delete` removes, by name, the Deployment of a pool that an admin removes, after the server checked that the pool has no agents. A deprovision of a tenant still scales to zero. No `list`. |
| (core) | `serviceaccounts` | `create`, `patch` | Make sure that the ServiceAccount that a pool names exists, with the annotations of the pool (server-side apply). No `get`, `list` or `delete`: the ServiceAccount stays when its pool goes. |
| (core) | `secrets` | `create`, `patch` | Make sure that the agent-key Secret of each tenant exists (server-side apply). The pods get it as `CLOACINA_API_KEY`. The actuator uses its known name, with no `get`, `list`, `update` or `delete`. |
| `networking.k8s.io` | `networkpolicies` | `create`, `delete`, `patch` | Make sure that the agent NetworkPolicy of each tenant and the NetworkPolicy of each pool exist (server-side apply). `delete` removes the policy of a removed pool, by name. The chart grants it whenever `fleet.actuator=kubernetes`, so a later change of `fleet.networkPolicy.enabled` needs no RBAC change. No `get` or `list`. |
| (core) | `persistentvolumeclaims` | `create`, `delete`, `get` | The cache claim `cloacina-compiler-cache` of the compiler of a tenant. `get` checks if it exists. The actuator makes it one time, and deletes it with the tenant. No `patch`: the actuator never changes a claim that exists. No `list` or `update`. |
| (core) | `pods` | `list`, `patch` | Before a pool loses agents, the actuator lists the agent pods of the pool by their app label. It sets `controller.kubernetes.io/pod-deletion-cost` on them, so that the ReplicaSet deletes the pods of idle agents first. No `get` or `delete`: the ReplicaSet deletes the pod when the replica count goes down. |

Without the `pods` rule (a ClusterRole from an older chart), the actuator
cannot select which pod goes. A pool with a busy agent then keeps its pods. A
pool with no busy agent scales down as before.

The ClusterRole applies to the full cluster. So the `serviceaccounts` rule
lets the server write the annotations of a ServiceAccount in any namespace, as
the `secrets` rule lets it write Secrets. The actuator writes only in tenant
namespaces. An upgrade of the chart from a version before pools brings the new
verbs. With the old ClusterRole, a server fails to reconcile a pool that names
a ServiceAccount, and cannot remove a pool.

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
  and to the `cloacina-server` pods on the server port. The agents need only
  this path to register, send heartbeats and get work. The actuator finds the
  server from `CLOACINA_SERVER_NAMESPACE` (the namespace of this release) and
  `CLOACINA_SERVER_POD_SELECTOR` (the pod labels of the server). The chart
  renders both. To skip the policy, set `fleet.networkPolicy.enabled=false`.
  The RBAC verb stays granted, so you can turn the policy on again with no
  RBAC change.
- **More egress for each pool.** Each pool has its own NetworkPolicy,
  `cloacina-agent-pool-<pool>`. It selects the pods of the pool and allows the
  CIDR blocks of the `extra_egress` setting of the pool (for object storage, a
  catalog, a cloud API). With no rules it allows nothing more, so the default
  stays DNS and the server only. The actuator writes it only when it writes
  the tenant policy.

> **Restricted clusters.** The agent pods pass `restricted`, so you can label
> tenant namespaces `pod-security.kubernetes.io/enforce: restricted`.

### A compiler for each tenant

With `fleet.actuator=kubernetes`, the server runs one compiler for each
tenant, `public` included (`fleet.compiler.enabled`, default `true`). Each
compiler is a Deployment `cloacina-compiler` in the namespace of the tenant
(`cloacina-tenant-public` for `public`), with `--tenant-schema <tenant>`.

- The chart then does not render its own compiler (`compiler.enabled`). It
  renders it only when the fleet compilers are off: for `public`, with the
  database URL of the chart, in the single-trust install.
- The server creates the compiler of a tenant when the build queue of the
  tenant first has a package.
- It sets the compiler to 0 replicas when the queue has been empty for
  `fleet.compiler.cooldownSeconds`.
- It deletes the compiler when you remove the tenant.

A package that you publish to a tenant created after the install gets its
build with no manual step. A deployment with `T` tenants runs between 0 and
`T` tenant compilers. Each is for a tenant that has a package to build, or
that built one in the last cooldown.

```yaml
fleet:
  actuator: kubernetes
  compiler:
    enabled: true
    cooldownSeconds: 300
    # Where builds get crates from: internet | all | none
    egress: internet
```

| Value | Default | Purpose |
|---|---|---|
| `fleet.compiler.enabled` | `true` | Run a compiler for each tenant. |
| `fleet.compiler.image.repository`, `.tag` | the image of `compiler.image` | The compiler image. |
| `fleet.compiler.cargoFlags` | `[build, --lib]` | The full cargo flag list of a build. An empty list keeps the compiler's `build --release --lib --frozen --offline`. |
| `fleet.compiler.vendorDir` | `""` | A cargo home in the image for offline builds (`--vendor-dir`). |
| `fleet.compiler.targetDir` | `/workspace/target` | The cargo target folder when there is no cache claim, on an `emptyDir`. With the claim it is `/var/cloacina/cache/target`. |
| `fleet.compiler.buildTimeoutSeconds` | `0` (the compiler's 600) | The wall-clock limit of one build. |
| `fleet.compiler.cooldownSeconds` | `300` | How long the queue of a tenant must be empty before the server sets its compiler to 0 replicas. |
| `fleet.compiler.cacheSize` | `8Gi` | Size limit of each cache `emptyDir` (cargo home, target folder), when there is no cache claim. |
| `fleet.compiler.hardened` | `true` | Not root, read-only root filesystem, no capabilities, the writable paths on volumes. |
| `fleet.compiler.resources` | requests `500m`/`1Gi`, limits `2`/`4Gi` | Requests and limits of the compiler container. |
| `fleet.compiler.databaseUrlSecretRef` | empty (the URL of the server) | A Secret in the release namespace with a URL that tells the tenant compilers where the database is. The compilers do not use its user and password: each compiler connects as the build role of its tenant. |
| `fleet.compiler.egress` | `internet` | Crate egress of the compiler pods: `internet` (TCP 443 to public IPv4 addresses), `all`, or `none`. |
| `fleet.compiler.egressCidrs` | `[]` | More egress CIDR blocks, all ports (a mirror, a git host, a proxy). |
| `fleet.compiler.databaseCidrs` | `[]` | CIDR blocks of the database. Empty: the database port is open to all destinations. |
| `fleet.compiler.cacheClaim.enabled` | `true` | A PersistentVolumeClaim `cloacina-compiler-cache` for each tenant compiler, for its cargo home, target folder and `uv` cache. The claim stays when the compiler goes to 0, and goes with the tenant. Hardened pods only. `false`: `emptyDir` volumes. |
| `fleet.compiler.cacheClaim.size` | `20Gi` | The requested size of the claim. |
| `fleet.compiler.cacheClaim.storageClass` | `""` (the default class of the cluster) | The storage class of the claim. |
| `fleet.compiler.homeSize` | `4Gi` | Size limit of the home volume of a hardened pod, where the build folder is. |
| `fleet.compiler.python.platforms` | `[]` (the compiler's `aarch64-linux`, `x86_64-linux`) | The platforms to vendor Python dependencies for. |
| `fleet.compiler.python.version` | `""` (the compiler's 3.11) | The Python of the wheels. |
| `fleet.compiler.python.indexUrl`, `.indexUrlSecretRef` | `""` (PyPI) | The package index; the server puts it in the Secret `cloacina-compiler-db`. |
| `fleet.compiler.python.wheelDir` | `""` | A folder of wheels in the image. |
| `fleet.compiler.python.offline` | `false` | No network for Python builds; with `hardened` it needs `wheelDir`. |
| `fleet.compiler.python.uvCacheDir` | `""` (hardened: `/var/cloacina/cache/uv` on the claim, or `/var/cloacina/uv-cache` with no claim) | The `uv` cache folder. |
| `fleet.compiler.python.cacheSize` | `4Gi` | Size limit of the `uv` cache volume of a hardened pod with no claim. |

[Python in the compilers the server makes](../running-the-compiler/#python-in-the-compilers-the-server-makes)
tells you about the image, the egress of each mode, the space and the cost of
a cold start.

What the server writes for the compiler in a tenant namespace:

- The Deployment `cloacina-compiler`. Its pod template has the annotation
  `cloacina.io/build-credential`.
- The Secret `cloacina-compiler-db`. It holds the URL of the build role of the
  tenant (`<tenant>$build`), which the pod reads as `DATABASE_URL`. When a
  Python index URL is set, it also holds that URL (key `python-index-url`).
  The server sets a new password each time it starts the compiler, writes the
  Secret only then, and keeps no copy. The role can reach the six build tables
  of the schema of the tenant and nothing else.
- The PersistentVolumeClaim `cloacina-compiler-cache` (with
  `fleet.compiler.cacheClaim.enabled` and `hardened`). The server makes it one
  time with `create` after a `get`, and deletes it with the tenant. This needs
  the RBAC rule on `persistentvolumeclaims` (`create`, `delete`, `get`) that
  the chart renders with the actuator.
- The NetworkPolicy `cloacina-compiler` (when `fleet.networkPolicy.enabled`):
  no ingress; egress to DNS, to the database port, and to the crate sources
  that `fleet.compiler.egress` and `fleet.compiler.egressCidrs` allow.

These need no RBAC verb other than the table above. The server has no
`delete` on Secrets. So when you remove a tenant, the server writes an empty
value over `cloacina-compiler-db`. It does this with a patch, at each call of
the tenant delete. It empties a Secret that exists, whatever remains of the
Deployment. It makes no Secret for a tenant that has none.

With the cache claim (the default), the cargo home, the target folder and the
`uv` cache are on the claim. They stay when the server sets the compiler to 0.
Only the first start of the compiler of a tenant, or a start on a new claim,
is a cold start. With no claim, these caches are `emptyDir` volumes. Each
start of the compiler of a tenant is then a cold start, and its first build
downloads and compiles each dependency.

With `postgresql.enabled`, the chart gives the tenant compilers the bundled
database by its full Service name. With `database.url` or
`databaseUrlSecretRef`, the host in the URL must resolve from the tenant
namespaces.

[Run cloacina-compiler in Production](../running-the-compiler/#how-many-compilers-a-deployment-runs)
gives the details: the scale rules, the pod, the database credential, and an
install with no route to a registry.

### Fail-closed guard

At start, the actuator checks the platform that it runs on. On a mismatch it
**refuses to start**, so a wrong configuration stops the server and never
scales the wrong platform. `CLOACINA_FLEET_ACTUATOR=kubernetes` needs a server
in the cluster (`KUBERNETES_SERVICE_HOST`, or a ServiceAccount token mount).
Otherwise the server exits with an error. The chart sets `kubernetes` only
together with the ServiceAccount, so a chart install meets this condition. See
[Execution-Agent Fleet](../../../explanation/service/execution-agent-fleet/#pluggable-actuators--substrate-guard)
for the concept, and
[Environment Variables](../../../reference/environment-variables/#fleet-actuator--autoscaler)
for the settings of the autoscaler.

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
for the state that stays on one replica: the fleet result waits, which
another replica takes over, and the placement of reactors. When you increase
the replica count,
the chart adds two items for high availability:

| Value | Default | Effect |
|------|---------|--------|
| `podDisruptionBudget.enabled` | `true` | Renders a PodDisruptionBudget, **only** when `replicaCount > 1`. A PDB over one replica would block node drains. |
| `podDisruptionBudget.minAvailable` | `1` | The fewest server replicas that stay available during voluntary disruptions (drains, rolling updates). |
| `affinity` | `{}` (the default rule) | When not set, the chart applies a **soft** pod anti-affinity. It prefers to put replicas on different hosts (`topologyKey: kubernetes.io/hostname`, preferred, so it never blocks the scheduler). Set `affinity` to replace it. |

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

**0.13.0 is a full stop.** Scale the server Deployment to zero. Wait until
each pod has stopped. Then upgrade and scale up again. The first 0.13.0 start
moves the global tables into the schema `cloacina_global`. After that, a 0.12
pod does not work. See the 0.13.0 upgrade note in
[Production Deployment](../production-deployment/#upgrading-the-server).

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
releases ([Schema versions](../production-deployment/#schema-versions)).

Before the upgrade, stop the compilers and stop package uploads. Start them
again when each server pod runs the new version. A compiler runs no
migration. If it starts before the server has migrated, it waits for the
server, up to 10 minutes.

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
- [Running the cloacina-server Docker image](../running-the-server-image/):
  the image that the chart deploys.
- [Production Deployment](../production-deployment/): scale and harden the
  server.
