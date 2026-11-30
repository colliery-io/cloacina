# cloacina-server Helm chart

Official Helm chart for the [Cloacina](https://cloacina.dev) HTTP API
server. Pairs with the `ghcr.io/colliery-io/cloacina-server` image.

CLOACI-I-0111 / T-0605.

## Install

### From the OCI registry

```sh
helm install cloacina \
  oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version 0.1.0 \
  --set database.url=postgres://user:pass@host:5432/cloacina \
  --set fleet.actuator=kubernetes
```

### From a local clone

```sh
helm install cloacina ./charts/cloacina-server \
  --set database.url=postgres://user:pass@host:5432/cloacina \
  --set fleet.actuator=kubernetes
```

### With bundled Postgres (demo / dev only)

```sh
helm dependency update ./charts/cloacina-server
helm install cloacina ./charts/cloacina-server \
  --set postgresql.enabled=true \
  --set postgresql.auth.password=$(openssl rand -hex 16) \
  --set fleet.actuator=kubernetes
```

The chart fails fast if you don't configure exactly one of:
- `database.url`
- `databaseUrlSecretRef.name`
- `postgresql.enabled=true`

It also fails unless the install says where tenant tasks run (CLOACINA-T-1075):
- `fleet.actuator=kubernetes`: the server makes each tenant's agents;
- `fleet.externalAgents=true`: you run the agents, for example with the
  `cloacina-agent` chart;
- `server.singleTrust=true`: tenant code runs in the server process.

## Where tenant tasks run

By default the server runs no tenant code in its own process. It loads each
package from the metadata document its compiler stored, opens no tenant
library and imports no tenant Python module, and sends every task to an agent
of the tenant. A task waits until such an agent can take it. A poll trigger's
polls also run on an agent of the tenant; a tenant with a poll trigger keeps
one agent. A package that uses a native provider or Python reactive code does
not load; its `build_error` names what it uses.

`server.singleTrust=true` (`--single-trust`) is for a server whose every
tenant is trusted as much as the server. The server then loads packages and
runs tasks in its own process, where each tenant's code reaches the database,
the secrets key and the other tenants' data. The server logs a warning at
start.

## Common values

| Key | Default | Description |
|-----|---------|-------------|
| `image.repository` | `ghcr.io/colliery-io/cloacina-server` | Image to pull |
| `image.tag` | `Chart.AppVersion` | Image tag (override to pin a server release) |
| `replicaCount` | `1` | Pod replicas |
| `database.url` | `""` | Plaintext Postgres URL |
| `databaseUrlSecretRef.name` | `""` | Secret holding `DATABASE_URL` |
| `postgresql.enabled` | `false` | Install Bitnami's Postgres in-cluster |
| `apiKeySecretRef.name` | `""` | Secret for `CLOACINA_BOOTSTRAP_KEY` |
| `server.requireSignatures` | `false` | Reject unsigned packages |
| `server.singleTrust` | `false` | Tenant code runs in the server process: packages load in process and tasks may run there (`--single-trust`) |
| `fleet.actuator` | `none` | `kubernetes`: the server makes each tenant's agents |
| `fleet.externalAgents` | `false` | `true`: you run the agents; with `fleet.actuator=none` the server makes none |
| `server.tenantRunnerCacheSize` | `256` | Warning limit on per-tenant runners; none is stopped at the limit |
| `context.warnBytes` | `1048576` | Size in bytes above which a task context is logged as a warning and counted (`0` = off) |
| `context.maxBytes` | `16777216` | Largest size in bytes of a task context; a task with a larger one fails and is not retried (`0` = off) |
| `server.logFormat` | `text` | Format of the server's log lines on stderr: `text` or `json` (`--log-format`) |
| `fleet.actuator` | `none` | `none` or `kubernetes` (`CLOACINA_FLEET_ACTUATOR`). The chart does not offer `docker`: the Docker actuator is for one user on one machine, not for several teams on one server, since every tenant's containers share one Docker host and one network, with no namespaces, no network policies and no hardened pods |
| `fleet.agentDrainSeconds` | `""` | Seconds a managed agent drains on SIGTERM; the agent pods' grace period is this plus 15; empty: not set (agent default 25 s); used when `fleet.actuator` is `kubernetes` (`CLOACINA_AGENT_DRAIN_SECONDS`) |
| `fleet.agentLogFormat` | `text` | Format of the log lines of the agents the fleet actuator starts: `text` or `json`; the server sets it on each agent pod; used when `fleet.actuator` is `kubernetes` (`CLOACINA_AGENT_LOG_FORMAT`) |
| `server.taskLogUrlTemplate` | `""` | URL of a task's logs in your log stack, with `{tenant}`, `{execution_id}`, `{task}`, `{attempt}`; the UI shows it as a link on each task; empty = no link (`--task-log-url-template`) |
| `service.type` | `ClusterIP` | Service type |
| `ingress.enabled` | `false` | Provision an Ingress |
| `serviceMonitor.enabled` | `false` | Emit a Prometheus operator `ServiceMonitor` |
| `metrics.enabled` | `true` | Serve `/metrics` on its own port and Service; the API port answers 404 for it |
| `metrics.port` | `9090` | Port of the metrics listener |
| `metrics.networkPolicy.enabled` | `true` | The metrics port of the server (and compiler) pods open only to `from`; `false` opens it to every source |
| `metrics.networkPolicy.from` | `[]` | NetworkPolicy peers allowed to reach the metrics port; empty admits nobody |
| `server.networkPolicy.enabled` | `true` | The API port open only to the server pods, the managed agents and `from`; `false` opens it to every source |
| `server.networkPolicy.from` | `[]` | NetworkPolicy peers allowed to reach the API port: the ingress controller or gateway, agents you run, tools |
| `compiler.networkPolicy.from` | `[]` | NetworkPolicy peers allowed to reach the chart compiler's port 9000; empty admits nobody |
| `postgresql.networkPolicy.enabled` | `true` | Bundled Postgres open only to the server, the compilers and `from` |
| `postgresql.networkPolicy.from` | `[]` | More NetworkPolicy peers allowed to reach bundled Postgres |
| `postgresql.auth.password` | `""` | Bundled Postgres password; empty generates one and keeps it across upgrades |
| `server.databaseWaitTimeoutSeconds` | `60` | Seconds the server waits at start for the database, with retries; `0` = one try (`CLOACINA_DATABASE_WAIT_TIMEOUT_S`) |
| `retention.runHistoryDays` | `0` | Days to keep a finished run; `0` keeps run history for ever (`CLOACINA_RUN_HISTORY_RETENTION_DAYS`) |
| `retention.outboxAckedSeconds` | `0` | Seconds to keep an acked `delivery_outbox` row; `0` keeps the rows for ever (`CLOACINA_OUTBOX_ACKED_RETENTION_S`) |
| `retention.taskOutputDays` | `30` | Days to keep the stored output of a task attempt, whether `retention.runHistoryDays` is set or not; `0` keeps it for ever (`CLOACINA_TASK_OUTPUT_RETENTION_DAYS`) |
| `retention.intervalSeconds` | `300` | Seconds between passes of the retention job (`CLOACINA_RETENTION_INTERVAL_S`) |
| `taskOutput.maxBytes` | `262144` | Bytes of the end of each fleet task attempt's output that are kept; `0` keeps none (`CLOACINA_TASK_OUTPUT_MAX_BYTES`) |
| `fleetTaskTimeLimits.defaultSeconds` | `300` | Time limit of a fleet task that sets none, and of a graph firing on the fleet (`CLOACINA_FLEET_TASK_TIMEOUT_S`) |
| `fleetTaskTimeLimits.maxSeconds` | `86400` | Longest time limit a fleet task can get (`CLOACINA_FLEET_TASK_TIMEOUT_MAX_S`) |
| `fleetTaskTimeLimits.artifactFetchWaitSeconds` | `300` | Seconds a fleet task waits, per attempt, while agents cannot fetch its package artifact; `0` = the first failed fetch fails the attempt (`CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S`) |
| `packages.maxPackageBytes` | `104857600` | The largest package archive, in bytes, that an upload accepts (`CLOACINA_MAX_PACKAGE_BYTES`) |
| `packages.maxUnpackedBytes` | `524288000` | The largest size, in bytes, that a package archive may unpack to; set on the server and on the chart's compiler (`CLOACINA_MAX_UNPACKED_BYTES`) |
| `fleet.graphFirings` | `inline` | Where an agent runs a graph firing: `inline` in the agent process, or `worker` in a worker process with the limits, time limit and cancel of a task; any other value stops the server (`CLOACINA_FLEET_GRAPH_FIRINGS`) |
| `alertWebhook.url` | `""` | URL that gets a JSON `POST` when a run ends; empty = off (`CLOACINA_ALERT_WEBHOOK_URL`) |
| `alertWebhook.urlSecretRef.name` / `.key` | `""` / `url` | Existing Secret that holds the URL; used in place of `alertWebhook.url` |
| `alertWebhook.events` | `[failed]` | Run outcomes that send an alert: `failed`, `completed`, `cancelled`, `all` (`CLOACINA_ALERT_WEBHOOK_EVENTS`) |
| `alertWebhook.timeoutSeconds` | `10` | Seconds allowed for one request (`CLOACINA_ALERT_WEBHOOK_TIMEOUT_S`) |
| `alertWebhook.maxAttempts` | `8` | The most sends of one alert (`CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS`) |
| `alertWebhook.publicBaseUrl` | `""` | Public URL of the server, for the links in an alert (`CLOACINA_PUBLIC_BASE_URL`) |
| `alertWebhook.secretRef.name` / `.key` | `""` / `secret` | Existing Secret that holds the signing secret (`CLOACINA_ALERT_WEBHOOK_SECRET`) |
| `fleet.compiler.cacheClaim.enabled` | `true` | A PersistentVolumeClaim `cloacina-compiler-cache` per tenant compiler for its cargo home, target directory and uv cache, kept across scale to zero and deleted with the tenant; `false` uses emptyDirs (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM`) |
| `fleet.compiler.cacheClaim.size` | `20Gi` | Requested size of the claim (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE`) |
| `fleet.compiler.cacheClaim.storageClass` | `""` | Storage class of the claim; empty = the cluster's default class (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS`) |
| `fleet.compiler.homeSize` | `4Gi` | Size limit of the home volume of a hardened tenant compiler pod (`CLOACINA_TENANT_COMPILER_HOME_SIZE`) |
| `fleet.compiler.python.*` | compiler defaults | Python settings of the tenant compilers: `platforms`, `version`, `indexUrl` or `indexUrlSecretRef` (put in the tenant's Secret `cloacina-compiler-db`), `wheelDir`, `offline`, `uvCacheDir`, `cacheSize` (`4Gi`) (`CLOACINA_TENANT_COMPILER_PYTHON_*`) |
| `livenessProbe`/`readinessProbe`/`startupProbe` | `/v1/health` HTTP probes | Override or disable per probe |

See [`values.yaml`](./values.yaml) for the full reference.

## Probes

All three Kubernetes probes hit `/v1/health` over HTTP. `startupProbe`
gives the server up to 5 minutes (60 × 5s) to come up — useful when the
DB migration takes a while on first install.

Disable any probe with `--set <probe>=null`.

## Security

The image runs as uid `10001` with `readOnlyRootFilesystem: true`.
Writable paths (`/home/cloacina`, `/tmp`) are backed by `emptyDir`
volumes. All Linux capabilities are dropped.

If you run with PodSecurity admission `restricted`, the defaults pass
without further changes.

## Network policies and TLS

The server listens on plain HTTP. TLS between clients, agents and the
server ends in the cluster: a service mesh with mTLS, or a gateway or
ingress in front of the server. An install with neither sends API keys in
clear text inside the cluster. See the
[Transport Security](https://cloacina.dev/platform/how-to-guides/transport-security)
page.

The chart's NetworkPolicies are closed by default (CLOACINA-T-1069). They
need a CNI that enforces NetworkPolicy; on a CNI that does not, they
change nothing. Traffic from a pod's own node (the kubelet probes) is
allowed whatever the policy.

| Port | Open to by default | Value to open it |
|---|---|---|
| Server API, 8080 | the server pods; with `fleet.actuator=kubernetes`, the agent pods of the tenant namespaces | `server.networkPolicy.from` |
| Server metrics, 9090 | nobody | `metrics.networkPolicy.from` |
| Chart compiler, 9000 (`/health`, `/v1/status`) | nobody | `compiler.networkPolicy.from` |
| Bundled Postgres, 5432 | the server pods, the chart's compiler, the tenant compilers | `postgresql.networkPolicy.from` |

Each `from` is a list of NetworkPolicy peers. The ingress controller or
gateway goes in `server.networkPolicy.from`, with agents you run yourself
(`fleet.externalAgents`, the `cloacina-agent` chart):

```yaml
server:
  networkPolicy:
    from:
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: ingress-nginx
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: cloacina-agents
```

`server.networkPolicy.enabled=false` opens the API port (and the
compiler's port) to every source; `postgresql.networkPolicy.enabled=false`
opens bundled Postgres.

Bundled Postgres gets a generated password when `postgresql.auth.password`
is empty (the default). The chart keeps it in the Secret
`<release>-postgresql` (key `POSTGRES_PASSWORD`) and reads it back on each
`helm upgrade`; the server and the compiler take it from that Secret. A
password you set is used as it is; it goes into a URL, so use letters and
digits.

## Observability

`/metrics` has no authentication, and its labels hold tenant names,
workflow names and other names that tenants choose. By default the chart
keeps it off the API port:

- the server starts with `--metrics-bind 0.0.0.0:9090`; `:8080/metrics`
  answers 404;
- the ClusterIP Service `<fullname>-metrics` exposes port 9090;
- the NetworkPolicy of the server pods opens the metrics port only to the
  peers in `metrics.networkPolicy.from`. The list is empty by default:
  nobody reaches the metrics port until you name your Prometheus. It
  needs a CNI that enforces NetworkPolicy.

To scrape:

```yaml
metrics:
  networkPolicy:
    from:
      - namespaceSelector:
          matchLabels:
            kubernetes.io/metadata.name: monitoring
serviceMonitor:
  enabled: true          # scrapes the Service <fullname>-metrics every 30s
```

With `compiler.enabled=true` the compiler pods get the same:
`--metrics-bind`, the Service `<fullname>-compiler-metrics`, a
`ServiceMonitor` `<fullname>-compiler` and a NetworkPolicy.

`metrics.enabled=false` puts `/metrics` back on the API port, where
every client that can reach the API can read it, tenant agents included.
No metrics Service is rendered then.

## Retention, time limits and alerts

The chart sets these server settings as environment variables on the
server Deployment. Each default is the server's own, so an install with
no values behaves as the binary does.

```yaml
retention:
  runHistoryDays: 30        # 0 (the default) keeps run history for ever
  outboxAckedSeconds: 3600  # 0 (the default) keeps acked rows for ever
  intervalSeconds: 300

fleetTaskTimeLimits:
  defaultSeconds: 300       # a task with no limit of its own; a graph firing
  maxSeconds: 86400

alertWebhook:
  url: https://alerts.example.com/hook
  events: [failed]
  publicBaseUrl: https://cloacina.example.com
  secretRef:                # the signing secret, from an existing Secret
    name: cloacina-alerts
    key: secret
```

The retention and time limit variables are always rendered. The alert
variables are rendered only when a URL is set, by `alertWebhook.url` or
by `alertWebhook.urlSecretRef`.

The signing secret has no plain value in the chart. Create the Secret and
name it in `alertWebhook.secretRef`:

```sh
kubectl create secret generic cloacina-alerts \
  --from-literal=secret="$(openssl rand -hex 32)"
```

A webhook URL that holds a token belongs in a Secret too. Put it under a
key of a Secret and set `alertWebhook.urlSecretRef.name` and `.key` in
place of `alertWebhook.url`.

`server.extraEnv` is rendered after these variables. An entry there with
the same name takes the place of the chart's value.

## Upgrades

```sh
helm upgrade cloacina oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version 0.2.0 \
  --reuse-values
```

The deployment uses a `RollingUpdate` strategy with `maxSurge=1` /
`maxUnavailable=0`, so the old pod stays serving until the new one is
ready.

### Upgrade note: the bootstrap key and `apiKeySecretRef`

The bootstrap now runs at a start with no live platform admin key, even
when tenant keys exist (CLOACINA-T-1065). Rotate the bootstrap key with
`cloacinactl key create <name> --platform-admin`, revoke the old key, then
drop `apiKeySecretRef` and its Secret, or put a new value in it. A value
that was used before cannot be used again: a bootstrap with it fails the
start.

### Upgrade note: the API port and bundled Postgres are closed

`server.networkPolicy.enabled` and `postgresql.networkPolicy.enabled` are
new and `true` (CLOACINA-T-1069). After an upgrade with the old values, on
a CNI that enforces NetworkPolicy:

- The API port admits only the server pods and, with
  `fleet.actuator=kubernetes`, the managed agents. List every other client
  in `server.networkPolicy.from` before the upgrade: the ingress
  controller or gateway (the UI and `cloacinactl` from outside the cluster
  come through it), agents you run yourself, and tools in the cluster.
  `kubectl port-forward` still works.
- The chart's compiler port (9000) admits nobody; list a reader of
  `/v1/status` in `compiler.networkPolicy.from`.
- Bundled Postgres admits only the server and the compilers; list other
  clients (a backup job) in `postgresql.networkPolicy.from`.
- Bundled Postgres keeps its password: the chart reads it from the Secret
  `<release>-postgresql`, `cloacina` included on an install that kept the
  old default. To change it, `ALTER ROLE` in the database, then set
  `postgresql.auth.password` to the new value.
- With `fleet.actuator=kubernetes` and `fleet.networkPolicy.enabled`, the
  server does not start when it cannot write the agent NetworkPolicy: its
  log names the missing RBAC or variable.
- To keep the old behaviour, set `server.networkPolicy.enabled=false` and
  `postgresql.networkPolicy.enabled=false`.

### Upgrade note: `/metrics` moves off the API port

`metrics.enabled` and `metrics.networkPolicy.enabled` are now `true` by
default (CLOACINA-T-1032). After an upgrade with default values:

- `:8080/metrics` answers 404. Scrape `<fullname>-metrics:9090/metrics`.
- With `serviceMonitor.enabled=true` the `ServiceMonitor` moves to the
  metrics Service by itself. A scrape config written by hand must change
  its target.
- The NetworkPolicy admits nobody to port 9090 until
  `metrics.networkPolicy.from` lists the Prometheus pods.
- The NetworkPolicy also refuses ingress to the server pods on every
  port other than 8080 and the metrics port.
- The server image must have `--metrics-bind`: a release after 0.12.0.
  With an older image, set `metrics.enabled=false`.
- To keep the old behaviour, set `metrics.enabled=false`.

### Upgrade note: tenant tasks need agents, or single trust

Before `server.singleTrust` a default install ran every tenant's tasks in the
server process. After an upgrade with the old values:

- The chart fails at render until `fleet.actuator=kubernetes`,
  `fleet.externalAgents=true` or `server.singleTrust=true` is set.
- To keep running tasks in the server, set `server.singleTrust=true`.
- Without single trust, the server loads a package only once its compiler
  has stored the package's metadata document; upgrade the compiler with the
  server. A package with a native provider or Python reactive code is refused
  at its first load (`build_status` `failed`), and stays refused if the
  setting is turned on later: set `server.singleTrust=true` before the
  upgrade to keep such packages in service.
- A package with a poll trigger loads, and its polls run on the tenant's
  agents. A package that a server of the release before refused for its poll
  trigger stays refused: upload a new version of it.
- `CLOACINA_DEFAULT_EXECUTOR=default` in `server.extraEnv` stops the server
  at start without `server.singleTrust=true`.

### Upgrade note: a task reads only the secrets its package declares

Before this release a task could read every secret of its tenant
(CLOACINA-T-1081). After the upgrade:

- A task reads, for each secret name its package declares (`secrets(...)` in
  `#[workflow]`, `@cloaca.workflow_secrets(...)`), the stored secret the run
  binds to it. Any other name answers `secret not granted`, on agents and in
  the server process, with or without single trust.
- A package that reads a secret it does not declare stops working until a new
  version declares it. A package built before `secrets(...)` declares none
  and reads no secret.
- A package with no metadata document reads no secret. The compiler describes
  older packages after the upgrade.
- Each refusal by the server writes an audit row with the action
  `secret.refused`, the secret name and the package: list them with
  `GET /v1/tenants/{tenant}/audit?action=secret.refused` to find the
  packages to change.

### Upgrade note: stored secrets are bound to their tenant and name

Each stored secret is now bound to its tenant and its name, and each tenant's
data key to its tenant (CLOACINA-T-1071). The first server of this release
rewrites every stored secret once at start, under the migration lock. No step
is needed. With `replicaCount` above 1, or during the roll with the default
`maxSurge: 1`, a pod of the old version fails secret reads and writes of a
rewritten tenant until it stops; scale the old pods to zero first to avoid
that window. A rollback to the previous release cannot read the rewritten
secrets: restore the pre-upgrade database backup.

## Uninstall

```sh
helm uninstall cloacina
```

If `postgresql.enabled=true`, the bundled Postgres PVC is preserved by
default — delete it manually if you no longer need the data.

## See also

- [Deploying to Kubernetes](https://cloacina.dev/platform/how-to-guides/deploying-to-kubernetes)
- [Production Deployment](https://cloacina.dev/platform/how-to-guides/production-deployment)
