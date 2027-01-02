<!-- Written by helm-docs from README.md.gotmpl and values.yaml: edit those, then run `angreal helm docs`. -->
# cloacina-server Helm chart

Official Helm chart for the [Cloacina](https://colliery-io.github.io/cloacina/) HTTP API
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
polls also run on an agent of the tenant, and each reactor of a tenant runs
in a worker process on one of its agents; a tenant with a poll trigger or a
reactor keeps one agent. A `{{ VAR }}` in an accumulator's config is read
from `CLOACINA_VAR_<NAME>` in the agent's environment, not the server's.

`server.singleTrust=true` (`--single-trust`) is for a server whose every
tenant is trusted as much as the server. The server then loads packages and
runs tasks in its own process, where each tenant's code reaches the database,
the secrets key and the other tenants' data. The server logs a warning at
start.

## Values

Each value of [`values.yaml`](./values.yaml), with its default.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| image.repository | string | `"ghcr.io/colliery-io/cloacina-server"` | Image to pull. |
| image.tag | string | the chart's appVersion | Image tag. Empty: the chart's appVersion, so a `helm install` without `--set image.tag` pins to the chart's stated app version. Set it to pin a server release. |
| image.pullPolicy | string | `"IfNotPresent"` | Image pull policy. |
| imagePullSecrets | list | `[]` | Image pull secrets of the pods. |
| replicaCount | int | `1` | Pod replicas. The server is safe to run with more than one; see "High availability" in values.yaml. |
| updateStrategy | object | `{"rollingUpdate":{"maxSurge":1,"maxUnavailable":0},"type":"RollingUpdate"}` | Update strategy. RollingUpdate is the right default: the server is HTTP-stateless (state lives in Postgres) and connections drain naturally; the old pod serves until the new one is ready. |
| nodeSelector | object | `{}` | Node selector of the server pods. |
| tolerations | list | `[]` | Tolerations of the server pods. |
| affinity | object | `{}` | Pod affinity and anti-affinity. Empty (`{}`): the chart's default soft pod anti-affinity (CLOACI-T-0819), a preferred spread of server replicas across hostnames, so `replicaCount` above 1 lands on different nodes when possible without ever blocking scheduling. Any value here fully overrides the default. |
| podDisruptionBudget.enabled | bool | `true` | A PodDisruptionBudget keeps a minimum available during voluntary disruptions (node drains, rolling updates). Rendered only when enabled and `replicaCount` is above 1: a PDB over a single replica would block all voluntary disruption of that pod. |
| podDisruptionBudget.minAvailable | int | `1` | Pods the PodDisruptionBudget keeps available. |
| resources | object | `{"limits":{"cpu":"1000m","memory":"1Gi"},"requests":{"cpu":"100m","memory":"256Mi"}}` | Requests and limits of the server container. Modest defaults; raise them for production load. |
| database.url | string | `""` | Plaintext Postgres URL. Mutually exclusive with `databaseUrlSecretRef`; use the Secret if the URL holds credentials you don't want in values. |
| databaseUrlSecretRef.name | string | `""` | Name of an existing Secret holding the `DATABASE_URL` value. |
| databaseUrlSecretRef.key | string | `"DATABASE_URL"` | Key inside that Secret. |
| postgresql.enabled | bool | `false` | Install the bundled Postgres in the cluster (demo and dev only). |
| postgresql.image.repository | string | `"postgres"` | Image of the bundled Postgres. |
| postgresql.image.tag | string | `"17"` | Tag of the bundled Postgres image. |
| postgresql.auth.username | string | `"cloacina"` | Database user of the bundled Postgres. |
| postgresql.auth.password | string | `""` | Bundled Postgres password. Empty: the chart generates one at install and keeps it in the Secret `<release>-postgresql` (key `POSTGRES_PASSWORD`); an upgrade reads it back from that Secret (CLOACINA-T-1069). A value here is used as it is. Postgres takes the password at its first start only: to change it later, change it in the database too (`ALTER ROLE`). |
| postgresql.auth.database | string | `"cloacina"` | Database name of the bundled Postgres. |
| postgresql.networkPolicy.enabled | bool | `true` | Ingress to bundled Postgres (CLOACINA-T-1069): port 5432 is open only to the server pods, the chart's compiler, the build Jobs of the tenants (with `fleet.actuator=kubernetes` and `fleet.compiler.enabled`) and the peers in `from`. `false` leaves it open to every source. |
| postgresql.networkPolicy.from | list | `[]` | More NetworkPolicy peers allowed to reach bundled Postgres (a backup job, for example). |
| postgresql.persistence.enabled | bool | `true` | Keep the bundled Postgres data on a PersistentVolumeClaim. |
| postgresql.persistence.size | string | `"10Gi"` | Size of the claim. |
| postgresql.persistence.storageClassName | string | `""` | Storage class of the claim; empty: the cluster's default class. |
| apiKeySecretRef.name | string | `""` | Secret holding a known value for the bootstrap key (`CLOACINA_BOOTSTRAP_KEY`). Empty: on first start cloacina-server makes a platform admin API key and writes it to `/home/cloacina/.cloacina/bootstrap-key` in the pod; it is not logged. The home is an emptyDir, so the file is lost when the pod restarts: read it at once, or pin a known value here. After the first start, make a second platform admin key, revoke this one, and drop the Secret (a revoked value cannot be used again). |
| apiKeySecretRef.key | string | `"bootstrap-key"` | Key inside that Secret. |
| server.bind | string | `"0.0.0.0:8080"` | Address the API listens on. |
| server.requireSignatures | bool | `false` | When true, `cloacina-server` rejects a package that is unsigned, or signed by a key that neither its tenant nor the server-wide org trusts. The server then does not start without `CLOACINA_SECRET_KEK` in `extraEnv`: it keeps the keys that sign the builds with it (CLOACINA-T-1781). |
| server.verificationOrgId | string | `""` | Server-wide trusted org UUID (optional). A key in it is trusted for every tenant; with none, each tenant trusts only its own keys. |
| server.singleTrust | bool | `false` | Single trust (`--single-trust`, CLOACINA-T-1075): every tenant is trusted as much as the server. When true the server loads each package in its own process (opens its library, imports its Python module) and runs tasks there; tenant code can then reach the database, the secrets key and every other tenant's data. When false the server opens no tenant code: it loads each package from the metadata its compiler stored and sends every task to the agent fleet, so the install needs `fleet.actuator=kubernetes` or `fleet.externalAgents=true`. |
| server.logFormat | string | `"text"` | Format of the server's log lines on stderr: `text` or `json` (one JSON object per line, for a log stack). `--log-format` (CLOACINA-T-1024). |
| server.taskLogUrlTemplate | string | `""` | Template of the URL of a task's logs in your log stack (`--task-log-url-template`, CLOACINA-T-1024). The placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}` are filled in for each task, and the UI shows the result as a link on the task. Must start with `http://` or `https://`. Empty: no link. |
| server.uiLoginMethods | list | `[]` | The sign-in tabs of the connect page of the UI, in order (`--ui-login-methods`, CLOACINA-T-1522): `sso`, `password`, `key`. The page opens on the first tab. The page does not show `sso` when the server has no OIDC sign-in. Empty: the tabs `password`, `key` and `sso`, and the page opens on `key`. This list changes only the page: it does not turn off a sign-in route. |
| server.tenantRunnerCacheSize | int | `256` | Warning limit on per-tenant runners; none is stopped at the limit. |
| server.tenantDeletionDrainTimeoutSeconds | int | `30` | Drain timeout (seconds) for in-flight workflows during tenant deletion. |
| server.databaseWaitTimeoutSeconds | int | `60` | Seconds the server waits at start for the database to accept a connection, with retries; after it the server exits with an error and the pod restarts. `0`: one try, no wait. `CLOACINA_DATABASE_WAIT_TIMEOUT_S` (CLOACINA-T-1035). |
| server.extraEnv | list | `[]` | Extra environment variables merged into the container's env list. Rendered after the chart's own variables: an entry with the same name takes the place of the chart's value. |
| server.networkPolicy.enabled | bool | `true` | Ingress to the API port (8080) of the server pods (CLOACINA-T-1069). It needs a CNI that enforces NetworkPolicy; on a CNI that does not, it changes nothing. With it on, the API port is open only to the server pods (a reactor inject forwarded between replicas), with `fleet.actuator=kubernetes` the agent pods of the tenant namespaces (label `cloacina.managed=true`), and the peers in `from`. `false` leaves the API port open to every source. |
| server.networkPolicy.from | list | `[]` | NetworkPolicy peers allowed to reach the API port. Every other client of the API goes here: the ingress controller or gateway (the UI and cloacinactl from outside the cluster come through it), agents you run yourself (`fleet.externalAgents`, the cloacina-agent chart), and tools in the cluster. |
| context.warnBytes | int | `1048576` | Size in bytes above which a task context is logged as a warning and counted in `cloacina_context_size_warnings_total` (`CLOACINA_CONTEXT_WARN_BYTES`). Default 1 MiB; `0`: off. |
| context.maxBytes | int | `16777216` | Largest size in bytes of a task context; a task with a larger one fails and is not retried (`CLOACINA_CONTEXT_MAX_BYTES`). Default 16 MiB; `0`: off. |
| reactorLimits.valueMaxBytes | int | `8192` | Largest size in bytes of one value into an accumulator, and of one value an accumulator gives its reactor. An injected event over it is refused; one from a stream source is dropped and counted (`CLOACINA_REACTOR_VALUE_MAX_BYTES`). Default 8 KiB; `0`: off. |
| reactorLimits.checkpointWarnBytes | int | `65536` | Size in bytes of a reactor's checkpoint above which it is logged and counted in `cloacina_reactor_checkpoint_size_warnings_total` (`CLOACINA_REACTOR_CHECKPOINT_WARN_BYTES`). Default 64 KiB; `0`: off. |
| reactorLimits.checkpointMaxBytes | int | `262144` | Largest size in bytes of a reactor's checkpoint. A larger one is not stored: the reactor runs on and shows as degraded (`CLOACINA_REACTOR_CHECKPOINT_MAX_BYTES`). Default 256 KiB; `0`: off. |
| reactorLimits.queueMaxBytes | int | `1048576` | Largest size in bytes of the values that wait in the queue of a `sequential` reactor. At the cap the reactor takes no new value until the queue is shorter (`CLOACINA_REACTOR_QUEUE_MAX_BYTES`). Default 1 MiB; `0`: off. |
| packages.maxPackageBytes | int | `104857600` | The largest package archive, in bytes, that an upload accepts; a larger upload gets status 413 (`CLOACINA_MAX_PACKAGE_BYTES`). Default 100 MiB. |
| packages.maxUnpackedBytes | int | `524288000` | The largest size, in bytes, that a package archive may unpack to (`CLOACINA_MAX_UNPACKED_BYTES`). Default 500 MiB. Set on the server and on the chart's compiler; the server passes it on to the agents its fleet actuator starts. Agents installed apart from this chart need the same value. |
| extraCaBundle.configMap | string | `""` | A ConfigMap in the release namespace that holds a PEM bundle under `extraCaBundle.key`. The chart mounts it read-only into the server and the chart's compiler and sets `CLOACINA_EXTRA_CA_BUNDLE` (`--extra-ca-bundle`). With `fleet.actuator=kubernetes` the server copies the bundle into a Secret `cloacina-extra-ca-bundle` of each tenant namespace and mounts it into the agents and compilers it starts. Agents installed apart from this chart need their own (the cloacina-agent chart's `extraCaBundle`). Set this or `extraCaBundle.secret`, not both. |
| extraCaBundle.secret | string | `""` | A Secret in the release namespace that holds the bundle; in place of `extraCaBundle.configMap`. |
| extraCaBundle.key | string | `"ca-bundle.pem"` | Key of the bundle in the ConfigMap or Secret. |
| fleet.actuator | string | `"none"` | Substrate of the fleet actuator (`CLOACINA_FLEET_ACTUATOR`). `none`: actuation off; no ServiceAccount, no RBAC and no actuator env are rendered. `kubernetes`: the server scales a per-tenant `cloacina-agent` Deployment in the tenant's own namespace, and the chart renders the least-privilege RBAC and binds it to the server pod; the RBAC is a ClusterRole that creates namespaces, Secrets, Deployments, ServiceAccounts and NetworkPolicies. The chart does not offer `docker`: the Docker actuator is for one user on one machine, not for several teams on one server, since every tenant's containers share one Docker host and one network, with no namespaces, no network policies and no hardened pods. |
| fleet.externalAgents | bool | `false` | `true`: you run the agents yourself, for example with the cloacina-agent chart, each with an `agent` key of its tenant. With `actuator: none` the server makes no agent; work waits until an agent of the tenant registers. |
| fleet.agentImage | string | `"ghcr.io/colliery-io/cloacina-agent:latest"` | Agent image the actuator runs for each tenant (`CLOACINA_AGENT_IMAGE`). |
| fleet.namespacePrefix | string | `"cloacina-tenant-"` | Kubernetes actuator: the first part of the name of each tenant namespace (`CLOACINA_FLEET_NAMESPACE_PREFIX`). The tenant `acme` has the namespace `cloacina-tenant-acme`. Two deployments in one cluster need two prefixes when they have a tenant of the same name; each deployment has the tenant `public`. The prefix has lower-case letters, digits and `-`, ends with `-`, has 40 characters or fewer, and does not start with `-` or `kube-`. Another value stops the server at start. Set it at the install: after a change the server makes new namespaces, and does not stop the agents in the old ones. |
| fleet.agentServerUrl | string | `""` | Server URL injected into spawned agents as `CLOACINA_SERVER` (`CLOACINA_AGENT_SERVER_URL`). Empty: the release's in-cluster Service FQDN (`http://<fullname>.<namespace>.svc.cluster.local:<port>`). The FQDN is required because agents run in per-tenant namespaces (`cloacina-tenant-<t>`), from which the short Service name does not resolve. |
| fleet.agentLogFormat | string | `"text"` | Format of the log lines of the agents the actuator starts: `text` or `json` (`CLOACINA_AGENT_LOG_FORMAT`). The server sets the same variable on each agent pod. `text` renders nothing and leaves the agent pods as they are; a change to `json` rolls them. Another value stops the server at start. The server's own format is `server.logFormat`. |
| fleet.agentDrainSeconds | string | `""` | Kubernetes actuator: how long (seconds) a managed agent drains on SIGTERM (`CLOACINA_AGENT_DRAIN_SECONDS`, CLOACINA-T-1029). The server and each agent get it under that name, and the agent pods' grace period is this plus 15. Empty: not set; the agent's default (25 s) and the Kubernetes default grace period (30 s). Setting it rolls the agent pods once. |
| fleet.serviceAccount.name | string | `""` | Name of the ServiceAccount the server runs as with `actuator=kubernetes`. Empty: `<fullname>-fleet`. |
| fleet.serviceAccount.annotations | object | `{}` | Annotations of that ServiceAccount. |
| fleet.agentResources | object | `{"limits":{"cpu":"1","memory":"1Gi"},"requests":{"cpu":"250m","memory":"256Mi"}}` | Resource requests and limits of each actuator-created cloacina-agent pod (CLOACI-T-0819), rendered as `CLOACINA_AGENT_*` env on the server and applied by the actuator. Tuned to the agent's real footprint: it embeds a CPython interpreter (PyO3) and unpacks a workflow/+vendor/ tree, so the memory limit is generous to avoid OOM-killing a Python-packaged workflow. |
| fleet.networkPolicy.enabled | bool | `true` | Per-tenant agent NetworkPolicy (CLOACI-T-0819). The actuator installs a NetworkPolicy in each tenant namespace: default-deny ingress, egress allowed only to cluster DNS and the cloacina-server. This is defense-in-depth: the server-side checks remain the real tenant-isolation boundary. Used with `actuator=kubernetes`. |
| fleet.networkPolicy.dnsNamespace | string | `"kube-system"` | Namespace the cluster DNS service runs in (DNS egress is allowed there). |
| fleet.compiler.enabled | bool | `true` | Tenant builds as Jobs, in the tenant's namespace (CLOACINA-T-1409); used only with `actuator=kubernetes`. With this on, the chart's own compiler (`compiler.*`) is not rendered. |
| fleet.compiler.image.repository | string | `""` | Image of the build Jobs. Empty: the image of the chart's own compiler (`compiler.image`). |
| fleet.compiler.image.tag | string | `""` | Tag of the tenant compiler image. Empty: the tag of the chart's own compiler (`compiler.image.tag`). |
| fleet.compiler.cargoFlags | list | `["build","--release","--lib","--locked"]` | The whole cargo flag list of a build (the compiler's `--cargo-flags-replace`). The default is an online release build that keeps the package's `Cargo.lock` (`--locked`): a lock that does not agree with `Cargo.toml` fails the build. A package with no `Cargo.lock` gets one from the fetch. Drop `--release` for a debug build: it compiles faster, and its code runs slower. An empty list keeps the compiler's own default, `build --release --lib --frozen --offline`, which needs `vendorDir`. |
| fleet.compiler.vendorDir | string | `""` | `--vendor-dir`: a cargo home inside the compiler image that holds every crate a build may use. For an install with no route to a registry. |
| fleet.compiler.allowLocalPaths | list | `[]` | `--allow-local-path`: the folders of the compiler image from which a package may use a provider or a crate by an absolute path. Empty: the build refuses a package that names an absolute path. The fetch and the build container get it. |
| fleet.compiler.devWorkspace | string | `""` | `--dev-workspace`: a cloacina workspace inside the image. Development only. |
| fleet.compiler.targetDir | string | `"/workspace/target"` | `--cargo-target-dir`. A hardened pod with `cache.kind=none` mounts an emptyDir here; with `cache.kind=volume` the target directory is `/var/cloacina/cache/target/<package name>`, on the claim. |
| fleet.compiler.buildTimeoutSeconds | int | `0` | `--build-timeout-s`. `0`: the compiler's default (600). The Job's `activeDeadlineSeconds` is this and 420 s more. |
| fleet.compiler.buildRlimitMem | string | `"8G"` | `--build-rlimit-mem` (`CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM`): the address space limit of each process of a build, as bytes or with the suffix `K`, `M` or `G`. It is not `resources.limits.memory`, the memory of the container. A build that needs more address space fails with `Cannot allocate memory (os error 12)`. |
| fleet.compiler.maxBuilds | int | `16` | The most build Jobs in the cluster, all tenants together (`CLOACINA_TENANT_COMPILER_MAX_BUILDS`). A tenant has 4 at most. |
| fleet.compiler.cacheSize | string | `"8Gi"` | Size limit of each of the two cache volumes (cargo home, target directory) with `cache.kind=none`. They are emptyDirs then: each build is cold. |
| fleet.compiler.hardened | bool | `true` | Pod hardening: not root (uid 10001), read-only root filesystem, no capabilities, the writable paths on emptyDir volumes. `false` runs the image as it is built, with its own filesystem: for a development image that carries its caches. |
| fleet.compiler.resources | object | `{"limits":{"cpu":"2","memory":"6Gi"},"requests":{"cpu":"1","memory":"4Gi"}}` | Requests and limits of a build Job pod. The pod lives only while it builds, so the request is near the peak of a heavy build. `CARGO_BUILD_JOBS` is the CPU limit, rounded up. |
| fleet.compiler.buildCaps.cpuRequest | string | `""` | Cap of the CPU request (`CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST`). |
| fleet.compiler.buildCaps.memoryRequest | string | `""` | Cap of the memory request (`CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST`). |
| fleet.compiler.buildCaps.cpuLimit | string | `""` | Cap of the CPU limit (`CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT`). |
| fleet.compiler.buildCaps.memoryLimit | string | `""` | Cap of the memory limit (`CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT`). The address space limit of a build that declares its memory limit is `buildRlimitMem` times the declared limit over `resources.limits.memory`. |
| fleet.compiler.buildCaps.timeoutSeconds | int | `0` | Cap of the build timeout in seconds (`CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S`). |
| fleet.compiler.databaseUrlSecretRef.name | string | `""` | Secret in the release namespace that holds the database URL the build Jobs connect with. Empty: the server's own `DATABASE_URL` (with `postgresql.enabled`, the bundled database by its full Service name). The server copies the URL into a Secret `cloacina-compiler-db` in each tenant namespace that has a build. The host of the URL must resolve from the tenant namespaces: a short Service name does not. |
| fleet.compiler.databaseUrlSecretRef.key | string | `"database-url"` | Key inside that Secret. |
| fleet.compiler.egress | string | `"internet"` | Egress of the build pods (their NetworkPolicy; written when `fleet.networkPolicy.enabled`). DNS and the database port are always allowed; this says where crates come from. `internet`: TCP 443 to every public IPv4 address, private and link-local ranges left out. `all`: every destination and port. `none`: nothing more (builds from `vendorDir`, or from `egressCidrs`). |
| fleet.compiler.egressCidrs | list | `[]` | More egress destinations, every port: a registry mirror, a git host, a proxy. |
| fleet.compiler.databaseCidrs | list | `[]` | CIDRs of the database. Empty: the database port of the URL is allowed to every destination. |
| fleet.compiler.homeSize | string | `"4Gi"` | Size limit of the home emptyDir of a hardened build pod (`CLOACINA_TENANT_COMPILER_HOME_SIZE`). The build folder is there, with the Python vendoring folders of a build: about 0.75 GiB at the peak of a build of a heavy set (286 MiB unpacked) for two platforms. |
| fleet.compiler.cache.kind | string | `"volume"` | `volume`: a PersistentVolumeClaim `cloacina-compiler-cache` per tenant, in its namespace, for the cargo home, a target directory per package name and the uv cache (`CLOACINA_TENANT_COMPILER_CACHE`). Made at the first build; kept between builds; deleted with the tenant. Hardened pods only. `none`: the three caches are emptyDirs (`cacheSize`, `python.cacheSize`), and each build is cold. `sccache`: the compiled dependencies are in an S3-compatible bucket (`cache.sccache.*`), and the three caches are emptyDirs. Only with `server.singleTrust=true`. |
| fleet.compiler.cache.accessMode | string | `"ReadWriteOnce"` | Access mode of the claim (`CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE`): `ReadWriteOnce` or `ReadWriteMany`. With `ReadWriteOnce` the build pods of a tenant get a pod affinity to each other, so they run on one node. |
| fleet.compiler.cache.size | string | `"20Gi"` | Requested size of the claim (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE`): the sum of the emptyDir limits it replaces, 8Gi cargo home, 8Gi target directory, 4Gi uv cache. Nothing prunes the claim: the target directories grow with the builds. A claim that exists is not changed. |
| fleet.compiler.cache.storageClass | string | `""` | Storage class of the claim (`CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS`). Empty: no storageClassName, the cluster's default storage class. |
| fleet.compiler.cache.sccache.bucket | string | `""` | The bucket (`CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET`). Required with `kind=sccache`. WARNING: sccache is for single-trust installs only. All tenants use one key. The build code of a tenant (a build.rs, a proc macro) can read that key. With it, the code can read the cache of each tenant and write entries under the prefix of another tenant. The chart does not render without `server.singleTrust=true`. |
| fleet.compiler.cache.sccache.endpoint | string | `""` | URL of an S3-compatible store, with `http://` or `https://` (`CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT`). Empty: AWS S3. An endpoint in the cluster also needs its CIDR in `egressCidrs`. |
| fleet.compiler.cache.sccache.region | string | `""` | Region of the bucket (`CLOACINA_TENANT_COMPILER_SCCACHE_REGION`). Empty: `auto` with an endpoint. Required without one. |
| fleet.compiler.cache.sccache.keyPrefix | string | `"cloacina"` | Key prefix (`CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX`). The builds of a tenant use `<keyPrefix>/<tenant>/`. |
| fleet.compiler.cache.sccache.existingSecret | string | `""` | Name of a Secret in the release namespace with the access key and the secret key. The server reads them at start and copies them into a Secret `cloacina-compiler-sccache` in each tenant namespace. Required with `kind=sccache`. |
| fleet.compiler.cache.sccache.accessKeyIdKey | string | `"access-key-id"` | Key of the access key id in `existingSecret`. |
| fleet.compiler.cache.sccache.secretAccessKeyKey | string | `"secret-access-key"` | Key of the secret access key in `existingSecret`. |
| fleet.compiler.python.platforms | list | `[]` | Platforms to vendor for, as `<arch>-<os>`. Empty: the compiler's default, `aarch64-linux` and `x86_64-linux`. |
| fleet.compiler.python.version | string | `""` | The Python the wheels are for (major.minor). Empty: 3.11. |
| fleet.compiler.python.indexUrl | string | `""` | The package index of the tenant `public`. Empty: PyPI. Another tenant never gets it: it sets its own index as a package source. The server puts it in the Secret `cloacina-package-sources` of the `public` tenant namespace, for the fetch container of a build only, never in the pod spec. An index inside the cluster has a private address: add its CIDR to `egressCidrs`. For a URL with a password use `indexUrlSecretRef`. |
| fleet.compiler.python.indexUrlSecretRef.name | string | `""` | An existing Secret in the release namespace that holds the index URL; used in place of `indexUrl`. |
| fleet.compiler.python.indexUrlSecretRef.key | string | `"index-url"` | Key inside that Secret. |
| fleet.compiler.python.wheelDir | string | `""` | A folder of wheel files in the image: one more place to find wheels, next to the index. With `offline=true` it is the only source. |
| fleet.compiler.python.offline | bool | `false` | No network for Python builds. With `hardened=true` it needs `wheelDir` (the uv cache can be empty), and `egress=none` fits it. |
| fleet.compiler.python.uvCacheDir | string | `""` | The cache folder of uv. Empty: in a hardened pod `/var/cloacina/cache/uv` on the cache claim, or its own emptyDir at `/var/cloacina/uv-cache` with `cache.kind=none`; else uv's default. Another folder must be writable: in a hardened pod only the volumes are. |
| fleet.compiler.python.cacheSize | string | `"4Gi"` | Size limit of the uv cache emptyDir of a hardened pod, with `cache.kind=none`. With `volume` the cache is a folder of the claim. |
| service.type | string | `"ClusterIP"` | Service type. |
| service.port | int | `8080` | Service port of the API. |
| service.annotations | object | `{}` | Annotations of the Service. |
| reactorAffinity.enabled | bool | `false` | Each replica advertises its pod IP when it claims a reactor (`CLOACINA_ADVERTISED_ADDRESS`, `http://<podIP>:<service.port>`), so an event injected on another replica is steered to the owner. Only meaningful with `replicaCount` above 1: a single replica owns every reactor, and leaving this off costs nothing. |
| retention.runHistoryDays | int | `0` | Days to keep a finished run (Completed, Failed or Cancelled), counted from when it finished. `0` keeps run history for ever: set a period to turn the deletes on. Runs that are not finished are never deleted. `CLOACINA_RUN_HISTORY_RETENTION_DAYS`. |
| retention.outboxAckedSeconds | int | `0` | Seconds to keep a `delivery_outbox` row after it was acked. `0` keeps the rows for ever: set a period to turn the deletes on. `CLOACINA_OUTBOX_ACKED_RETENTION_S`. |
| retention.taskOutputDays | int | `30` | Days to keep the stored output of a task attempt (CLOACINA-T-1091), whether `runHistoryDays` is set or not. `0` keeps it for ever. `CLOACINA_TASK_OUTPUT_RETENTION_DAYS`. |
| retention.intervalSeconds | int | `300` | Seconds between passes of the retention job. `CLOACINA_RETENTION_INTERVAL_S`. |
| taskOutput.maxBytes | int | `262144` | Bytes of the end of what each fleet task attempt writes on stdout and stderr that are kept with its result; longer output is cut at its start. `0` keeps none. `CLOACINA_TASK_OUTPUT_MAX_BYTES`. |
| fleetTaskTimeLimits.defaultSeconds | int | `300` | Time limit (seconds) of a fleet task that sets none of its own. `CLOACINA_FLEET_TASK_TIMEOUT_S`. |
| fleetTaskTimeLimits.maxSeconds | int | `86400` | Longest time limit (seconds) a fleet task can get; a task that asks for more gets this value. `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S`. |
| fleetTaskTimeLimits.artifactFetchWaitSeconds | int | `300` | How long (seconds) a fleet task waits, per attempt, while agents cannot fetch its package artifact; then the attempt fails. `0`: the first failed fetch fails the attempt. `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S`. |
| alertWebhook.url | string | `""` | URL that gets a JSON `POST` when a run ends (`CLOACINA_ALERT_WEBHOOK_URL`), for example `https://alerts.example.com/hook`. Empty: off. A URL that holds a token belongs in a Secret: use `urlSecretRef`. |
| alertWebhook.urlSecretRef.name | string | `""` | Name of an existing Secret that holds the URL. Used in place of `url` when set. |
| alertWebhook.urlSecretRef.key | string | `"url"` | Key inside that Secret. |
| alertWebhook.events | list | `["failed"]` | Run outcomes that send an alert: `failed`, `completed`, `cancelled`, or `all`. `CLOACINA_ALERT_WEBHOOK_EVENTS`. |
| alertWebhook.timeoutSeconds | int | `10` | Seconds allowed for one request. `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S`. |
| alertWebhook.maxAttempts | int | `8` | The most sends of one alert before it is dropped. `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS`. |
| alertWebhook.publicBaseUrl | string | `""` | Public URL of this server, for example `https://cloacina.example.com`. Used for the absolute links in an alert; empty: the alert holds paths only. `CLOACINA_PUBLIC_BASE_URL`. |
| alertWebhook.secretRef.name | string | `""` | Name of an existing Secret that holds the signing secret (`CLOACINA_ALERT_WEBHOOK_SECRET`). When set, each request carries the header `X-Cloacina-Signature`. The chart takes the secret only from a Secret, never as a plain value. |
| alertWebhook.secretRef.key | string | `"secret"` | Key inside that Secret. |
| tenants.items | list | `[]` | The tenants of the file, each one a tenant entry of the tenants file (`name`, `max_agents`, `refuse_dirty_packages`, `pools`, `members`, `workflow_secrets`). The chart writes them into the ConfigMap `<release>-tenants`. Not used when `existingConfigMap` is set. |
| tenants.allowEmpty | bool | `false` | Write `allow_empty: true` into the file. A file with no tenant is valid only with it. Not used when `existingConfigMap` is set. |
| tenants.existingConfigMap | string | `""` | A ConfigMap that holds the tenants file, owned apart from this release. The chart mounts it in place of its own ConfigMap. |
| tenants.existingConfigMapKey | string | `"tenants.yaml"` | The key of the tenants file in `existingConfigMap`. |
| tenants.pollSeconds | int | `30` | Seconds between two reads of the file (`--tenants-file-poll-s`). |
| ingress.enabled | bool | `false` | Provision an Ingress. |
| ingress.className | string | `""` | Ingress class name. |
| ingress.annotations | object | `{}` | Annotations of the Ingress. |
| ingress.hosts | list | `[{"host":"cloacina.example.com","paths":[{"path":"/","pathType":"Prefix"}]}]` | Hosts and paths of the Ingress. |
| ingress.tls | list | `[]` | TLS entries of the Ingress. |
| livenessProbe | object | `{"failureThreshold":5,"httpGet":{"path":"/health","port":"http"},"initialDelaySeconds":15,"periodSeconds":20,"timeoutSeconds":5}` | Liveness probe: HTTP `/health`. |
| shutdownDelaySeconds | int | `5` | Seconds a stopping replica keeps serving before it gets SIGTERM: a `preStop` sleep, so the Service drops the replica from its endpoints first and no request in flight to it is lost during a roll. 0 turns it off. Keep it below the pod's termination grace period (30 s by default). |
| readinessProbe | object | `{"failureThreshold":3,"httpGet":{"path":"/ready","port":"http"},"initialDelaySeconds":5,"periodSeconds":10,"timeoutSeconds":3}` | Readiness probe: HTTP `/ready`. |
| startupProbe | object | `{"failureThreshold":60,"httpGet":{"path":"/health","port":"http"},"periodSeconds":5}` | Startup probe: HTTP `/health`; gives the server up to 5 minutes (60 × 5s) to come up, for a long database migration on first install. |
| podSecurityContext | object | `{"fsGroup":10001,"runAsGroup":10001,"runAsNonRoot":true,"runAsUser":10001}` | Pod security context. The image runs as uid/gid 10001 by default; this reflects that, so any admission controller (PodSecurity, Kyverno) is happy. |
| securityContext | object | `{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},"readOnlyRootFilesystem":true}` | Container security context: no privilege escalation, read-only root filesystem (the writable paths `/home/cloacina` and `/tmp` are emptyDir volumes), all capabilities dropped. |
| podAnnotations | object | `{}` | Annotations of the server pods. |
| podLabels | object | `{}` | Labels of the server pods. |
| compiler.enabled | bool | `false` | The chart's own cloacina-compiler, which builds the packages of the `public` schema with the database URL the chart is given (the single-trust install). Rendered only when the fleet compilers are off (`fleet.actuator` is not kubernetes, or `fleet.compiler.enabled` is false); with them on, the server runs `public`'s compiler like every tenant's (CLOACINA-T-1063). |
| compiler.replicaCount | int | `1` | Compiler pod replicas. |
| compiler.image.repository | string | `""` | Compiler image. Empty: the server repository with `-compiler` swapped in. |
| compiler.image.tag | string | `""` | Compiler image tag. Empty: the chart's appVersion. |
| compiler.bind | string | `"0.0.0.0:9000"` | Address the compiler listens on (`/health`, `/v1/status`). |
| compiler.networkPolicy.from | list | `[]` | NetworkPolicy peers allowed to reach the compiler's bind port (`/health`, `/v1/status`), with `server.networkPolicy.enabled` (CLOACINA-T-1069). Empty: nobody. The kubelet probes come from the node and are not blocked. |
| compiler.pollIntervalMs | int | `1000` | Milliseconds between polls of the build queue. |
| compiler.allowLocalPaths | list | `[]` | `--allow-local-path`: the folders of the compiler container from which a package may use a provider or a crate by an absolute path. Empty: the compiler refuses a package that names an absolute path. |
| compiler.extraArgs | list | `["--cargo-flags-replace=build","--cargo-flags-replace=--release","--cargo-flags-replace=--lib","--cargo-flags-replace=--locked"]` | Extra CLI args. The default is a full override of the default cargo flag list (`--cargo-flags-replace`), dropping `--frozen`/`--offline` for online in-cluster builds: a release build that keeps the package's `Cargo.lock` (`--locked`), as `fleet.compiler.cargoFlags` does. `["--tenant-schema", "acme"]` makes a per-tenant build-isolation compiler. `--cargo-flag=<flag>` appends to the defaults instead. |
| compiler.builderKey.existingSecret | string | `""` | A Secret with the builder key that the compiler signs its builds with: 32 bytes as base64. Empty: the compiler uses the key that the server keeps for the tenant, and the server needs `CLOACINA_SECRET_KEK` in `server.extraEnv`. Without that, the builds have no signature, and the compiler does not start with `server.requireSignatures` (CLOACINA-T-1781). |
| compiler.builderKey.key | string | `"builder-key"` | The key in `existingSecret` that holds the builder key. |
| compiler.extraEnv | list | `[]` | Extra environment variables of the compiler container. Never set `CLOACINA_SECRET_KEK` here: the code of a package can read it. |
| compiler.python.platforms | list | `[]` | The platforms to vendor for, as `<arch>-<os>`. Empty: the compiler's default, the two platforms of the official agent image (`aarch64-linux` and `x86_64-linux`). A server or an agent on a platform that is not listed cannot load a package the compiler vendored. |
| compiler.python.version | string | `""` | The Python the wheels are for (major.minor). Empty: the compiler's default, 3.11, the Python of the official server and agent images. |
| compiler.python.indexUrl | string | `""` | The package index that wheels are downloaded from. Empty: PyPI. For a URL with a password, leave this empty and set `CLOACINA_COMPILER_PYTHON_INDEX_URL` from a Secret through `compiler.extraEnv`. |
| compiler.python.wheelDir | string | `""` | A folder of wheel files in the compiler image: one more place to find wheels, next to the index. With `offline=true` it is the only source. |
| compiler.python.offline | bool | `false` | No network for Python builds: every wheel must be in `wheelDir` (or, with no `wheelDir`, in the uv cache). A build that needs another wheel fails and names it. |
| compiler.python.uvCacheDir | string | `"/tmp/uv-cache"` | The cache folder of uv. The root filesystem of the pod is read-only, so the default is on the `/tmp` emptyDir. For offline builds from a cache that is baked into the image, name that folder and make the image's folder writable by the compiler's user. |
| compiler.buildCacheSize | string | `"8Gi"` | emptyDir size limit for the shared cargo target cache, and for the cargo home (`CARGO_HOME`, the crates cargo fetches; CLOACINA-T-1249). Each is its own emptyDir, so the pod can use up to twice this. |
| compiler.resources | object | `{"limits":{"cpu":"2","memory":"4Gi"},"requests":{"cpu":"500m","memory":"1Gi"}}` | Requests and limits of the compiler container. |
| compiler.securityContext | object | `{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},"readOnlyRootFilesystem":true}` | Security context of the compiler container; mirrors the server container hardening. |
| metrics.enabled | bool | `true` | Serve `/metrics` on its own port (`--metrics-bind`), with a container port `metrics` and a ClusterIP Service `<fullname>-metrics` that the ServiceMonitor (when enabled) scrapes; the API port answers 404 for it. With `compiler.enabled=true` the compiler pods get the same: a container port `cmp-metrics`, a Service `<fullname>-compiler-metrics` and a ServiceMonitor. `false` puts `/metrics` back on the API port (and on the compiler's bind port), where every client that can reach the API can read it; no metrics Service is rendered then. |
| metrics.port | int | `9090` | Port of the metrics listener. |
| metrics.networkPolicy.enabled | bool | `true` | The metrics port in the NetworkPolicy of the server pods (and of the compiler pods, when the compiler is enabled), with `metrics.enabled=true`. It needs a CNI that enforces NetworkPolicy; on a CNI that does not, it changes nothing. The metrics port is open only to the peers in `from`; the API port and the compiler's bind port follow `server.networkPolicy` and `compiler.networkPolicy`; every other ingress to those pods is refused. `false` leaves the metrics port open to every source. |
| metrics.networkPolicy.from | list | `[]` | NetworkPolicy peers allowed to reach the metrics port. The default, an empty list, admits nobody: name your Prometheus here. |
| serviceMonitor.enabled | bool | `false` | Emit a Prometheus operator `ServiceMonitor`. It scrapes `/metrics` on the metrics Service (and on the compiler's metrics Service, when the compiler is enabled); with `metrics.enabled=false` it scrapes the API Service. The Prometheus pods must be among the peers in `metrics.networkPolicy.from`. |
| serviceMonitor.interval | string | `"30s"` | Scrape interval. |
| serviceMonitor.scrapeTimeout | string | `"10s"` | Scrape timeout. |
| serviceMonitor.labels | object | `{}` | Extra labels of the ServiceMonitor. |

## Probes

The liveness and startup probes hit `/health` and the readiness probe hits
`/ready`, over HTTP. `startupProbe`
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
[Transport Security](https://colliery-io.github.io/cloacina/how-to/service/transport-security/)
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
| Bundled Postgres, 5432 | the server pods, the chart's compiler, the build Jobs of the tenants | `postgresql.networkPolicy.from` |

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
  defaultSeconds: 300       # a task with no limit of its own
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
  server. A package with a reactor needs a live agent of its tenant: the
  reactor runs on the agent, not in the server. A package that a server of
  an earlier release refused for a native provider or Python reactive code
  stays refused: upload a new version of it.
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
data key to its tenant (CLOACINA-T-1071). The first server of a release from
0.13.0 to 0.15.x rewrites every stored secret once at start, under the
migration lock. Later releases do not rewrite them and refuse a secret in the
old form (CLOACINA-T-1139): an upgrade from 0.12 or older must pass through a
release from 0.13.0 to 0.15.x. At start, the server logs a warning that names
each tenant whose data key does not unwrap in the bound form. With `replicaCount` above 1, or during the roll with the default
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

- [Deploying to Kubernetes](https://colliery-io.github.io/cloacina/how-to/service/deploying-to-kubernetes/)
- [Production Deployment](https://colliery-io.github.io/cloacina/how-to/service/production-deployment/)
