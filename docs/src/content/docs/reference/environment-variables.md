---
title: "Environment Variables"
description: "Reference for the environment variables that Cloacina reads"
sidebar:
  order: 25
---

This page lists the environment variables that the Cloacina programs read and
that no flag reads. A variable that a flag reads is on the generated flag
page, in the row of its flag:
[cloacina-server](../server-flags/), [cloacina-compiler](../compiler-flags/),
[cloacina-agent](../agent-flags/) and [cloacinactl](../cloacinactl-flags/).
The flag wins over the variable.

---

## Home folder

`CLOACINA_HOME` sets the home folder of `cloacinactl`, `cloacina-server` and
`cloacina-compiler`. It is the variable of the flag `--home`, and the flag
wins. With none of them, the home folder is `~/.cloacina`.

For `cloacinactl`, the home folder holds `config.toml` with the
[profiles](../../how-to/service/use-cli-profiles/), the logs, and the PID
files of `server start`, `compiler start` and the daemon. `server start` and
`compiler start` give the same home to the program that they start. The
server writes its bootstrap key to `bootstrap-key` in its home folder.

---

## Database

`DATABASE_URL` is the database connection URL of the server, the compiler and
the `admin` commands. `cloacinactl server start`, `compiler start` and
`admin cleanup-events` use the first of these that has a value:

1. The `--database-url` flag.
2. The `DATABASE_URL` environment variable.
3. The `database_url` key in `~/.cloacina/config.toml`.

With none of them, the command stops with an error that names the three
options. `cloacina-server` and `cloacina-compiler` read only the flag and the
variable.

- The scheme of the URL selects the backend: `postgresql://` or `postgres://` for PostgreSQL; `sqlite://`, a bare file path or `:memory:` for SQLite.
- The daemon does **not** read `DATABASE_URL`. It uses the SQLite database `~/.cloacina/cloacina.db`.
- Each tenant has its own PostgreSQL schema in the database of the URL.

---

## Server

These variables of the server have no flag.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_SECRET_KEK` | The key-encryption key (KEK) of the [tenant secrets](../../explanation/service/secrets/) store: base64 or hex of **exactly 32 bytes** (AES-256). It wraps the data key of each tenant, and encrypts the [builder keys](../../how-to/service/security/manage-builder-keys/). A server with `--require-signatures` does not start without it. Keep it stable and keep a backup: without it, the server cannot read the secrets, and a new value makes them unreadable. With no valid value, the secret routes answer `503` and a task that asks for a secret fails. Make one with `openssl rand -base64 32` or `openssl rand -hex 32`. | None (secrets off, no builder keys) |
| `CLOACINA_WORKFLOW_SECRETS_DIR` | The folder where an agent, or a single-trust server, reads the files of each [workflow secret](../../how-to/workflows/use-secrets/): one subfolder for each secret, one file for each key. The Kubernetes actuator mounts the Secrets at the default, so set it only for an agent that you run by hand. | `/var/run/cloacina/workflow-secrets` |
| `CLOACINA_ALERT_WEBHOOK_SECRET` | Shared secret that signs each alert request (`X-Cloacina-Signature`, HMAC-SHA256). The server never logs it, or the URL of the webhook. See [Alert on a Failed Run](../../how-to/service/alert-on-a-failed-run/). | None |
| `CLOACINA_ADVERTISED_ADDRESS` | The address of this server replica that it publishes when it claims a reactor. Another replica then sends the input of that reactor to this one. The Helm chart sets it when `reactorAffinity.enabled` is on. Not set: the replica publishes no address, and the input goes through the delivery outbox. | None |
| `CLOACINA_DEMO_TENANT_KEYS` | Demo stacks only. The server registers these API keys of tenants at start: `tenant:key[:role]`, separated by commas. | None |

The Helm chart `cloacina-server` sets many flag variables from its values
(`retention.*`, `fleetTaskTimeLimits.*`, `packages.*`, `context.*`,
`alertWebhook.*`). The `values.yaml` of the chart names the variable of each
value. The chart writes the alert variables only when it has a URL.

### Local login throttle

The server locks a username, and a source address, after too many failed local logins.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD` | Failed logins in a row for one username before the server locks it. The lowest value is `1`. | `5` |
| `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD` | Failed logins in a row from one source address before the server locks it. `0` turns the address lock off. | `50` |
| `CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S` | Seconds of the first lock of a username. Each further failure doubles it. | `30` |
| `CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S` | The longest lock, in seconds. An address lock always has this length. A counter with no failure for this time goes back to zero. | `900` |
| `CLOACINA_TRUST_PROXY_HEADERS` | `1`, `true`, `TRUE` or `yes`: the server reads the source address from `X-Forwarded-For`. Set it only behind a proxy that writes that header itself. | off (the socket peer) |

Behind a reverse proxy, the socket peer is the proxy for every user. Set `CLOACINA_TRUST_PROXY_HEADERS`, or set `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD=0`.

---

## Authentication (OIDC / SSO)

The server can send a login to an external OpenID Connect (OIDC) identity
provider, for single sign-on (SSO). OIDC is off by default. If one of
`CLOACINA_OIDC_ISSUER`, `CLOACINA_OIDC_CLIENT_ID` and
`CLOACINA_OIDC_REDIRECT_URI` has no value, the server does not mount the OIDC
login routes. Then only local accounts and API keys can log in.

The allowlist in `CLOACINA_OIDC_MAP` maps a valid OIDC identity to a Cloacina
principal. The server **denies** an identity that matches no rule. See
[Configure OIDC / SSO login](../../how-to/service/configure-oidc-sso/) for the
full setup.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_OIDC_ISSUER` | OIDC issuer URL, for discovery and JWKS. With the client ID and the redirect URI, it mounts the OIDC login routes. | None (OIDC off) |
| `CLOACINA_OIDC_CLIENT_ID` | The client ID registered at the identity provider. | None |
| `CLOACINA_OIDC_CLIENT_SECRET` | The client secret. Empty when the identity provider treats the client as public (PKCE). | Empty |
| `CLOACINA_OIDC_REDIRECT_URI` | The callback URL that the identity provider sends the browser to after login. It must match the `/v1/auth/callback` route of the server, as registered at the identity provider. | None |
| `CLOACINA_OIDC_SCOPES` | Comma-separated scopes that the login asks for. | `openid,email,profile,groups` |
| `CLOACINA_OIDC_MAP` | The allowlist of the platform admin that maps claims to `{tenant, role}`. See the rules below. | Empty (all identities denied) |
| `CLOACINA_OIDC_SESSION_MAX_AGE_S` | The full lifetime of an OIDC login session, in seconds. After it, refresh fails and the user logs in again. | `28800` (8 hours) |
| `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S` | How often, in seconds, a refresh reads the groups again at the identity provider, with the stored refresh token of the provider. Needs a refresh token from the provider and `CLOACINA_SECRET_KEK`. | `3600` (1 hour) |
| `CLOACINA_OIDC_SUCCESS_REDIRECT` | The browser login sends the browser here after a good login, and gives the memberships to the web app in the URL fragment. Not set: the callback returns the memberships as JSON. | None (JSON response) |

The rules of `CLOACINA_OIDC_MAP`:

- A `;` separates the rules. A rule is `<match>=<tenant>:<role>[:<max_priority>]`.
  Example: `group:acme-admins=acme:admin;domain:acme.com=acme:write`.
- `<match>` is `group:NAME`, `domain:NAME`, `sub:NAME` or `email:ADDRESS`.
  A `domain:` or `email:` rule matches only an identity whose ID token has
  `email_verified: true`. An `email:` rule compares the full address and
  ignores case.
- `<tenant>` can be `_` for a global principal.
- The optional `<max_priority>` (0 to 10) is the highest priority that a
  matched login can set. A value outside 0 to 10 stops the start. A rule with
  another shape also stops the start, and the error quotes it.
- The first rule that matches wins. The server denies an identity that
  matches none.
- The server reads it at start. Each refresh applies it to the claims stored
  at login. Thus a change applies after a rolling restart, and live sessions
  follow at their next refresh.
- The members of the tenants file (`--tenants-file`) add an `email:` rule
  each, before these rules. A change of the file needs no restart. See
  [Members from the tenants file](../../how-to/service/configure-oidc-sso/#members-from-the-tenants-file).

---

## Agent

The [agent](../../explanation/service/execution-agent-fleet/)
(`cloacina-agent`) reads a variable for each flag: see
[cloacina-agent flags](../agent-flags/#cloacina-agent). The API key has no
flag: the agent reads `CLOACINA_API_KEY` once, removes it from its
environment at start, and refuses `--api-key`. The actuators set some of the
variables on the agents that they start:

- `CLOACINA_SERVER` from `CLOACINA_AGENT_SERVER_URL`, and `CLOACINA_API_KEY`
  from a key that the actuator makes.
- `CLOACINA_AGENT_ID`: the Kubernetes actuator sets the name of the pod, so
  the server can select the pod that stops when a pool scales down.
- `CLOACINA_MAX_UNPACKED_BYTES`: the value of the server, when that is not the
  default.
- `CLOACINA_EXTRA_CA_BUNDLE`: the Kubernetes actuator, when the server has an
  extra CA file (`--extra-ca-bundle`). The server copies the file to the
  Secret `cloacina-extra-ca-bundle` of the tenant namespace, mounts it
  read-only at `/etc/cloacina/extra-ca` and sets the variable to
  `/etc/cloacina/extra-ca/ca-bundle.pem`. It does the same for the tenant
  compilers. The Docker actuator does not give the file to its agents.
- `CLOACINA_AGENT_MAX_CONCURRENCY` from the `max_concurrency` of the pool, and
  `CLOACINA_AGENT_POOL` for a pool other than `default`.
- `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS` from the
  `warm_worker_idle_seconds` of the pool, when the pool sets it.
- `CLOACINA_AGENT_CPU` and `CLOACINA_AGENT_MEMORY`: the Kubernetes actuator
  sets them from the limit of the pool, or from its request when it sets no
  limit. The Docker actuator sets them from the limits of the container.
- `CLOACINA_AGENT_DRAIN_SECONDS` and `CLOACINA_AGENT_LOG_FORMAT`: see
  [Actuator selection](#actuator-selection) and [Autoscaler](#autoscaler).

The actuators do not set `CLOACINA_AGENT_RESERVED_MEMORY`,
`CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR`, the other warm worker variables or
`CLOACINA_AGENT_TASK_OUTPUT_MASKING`. The agent does not delete the file of
`CLOACINA_API_KEY_FILE`.

---

## Fleet actuator & autoscaler

The server reads these variables. With them, the server can:

- Hold a limit on the agents of each tenant.
- Provision a pool of `cloacina-agent` workloads for each tenant, on a substrate (the *actuator*).
- Scale that pool from its waiting work (the *autoscaler*).

The actuator and the autoscaler run only with an actuator. With
`CLOACINA_FLEET_ACTUATOR=none` (the default), the server provisions no pool,
and the control loop does not start. A provisioned pool does work only when
the [default executor](../../explanation/service/execution-agent-fleet/) of
the server is `fleet`.

:::caution
The server checks `CLOACINA_FLEET_ACTUATOR` against the host at start. With `docker`, the server does not start in Kubernetes (a service-account token mount or `KUBERNETES_SERVICE_HOST`). It also does not start when `DOCKER_HOST` has a value that does not work, or when the Docker socket does not exist. `kubernetes` does not start when the server does not run in a cluster. A wrong actuator always stops the start.
:::

### Capacity limits and provisioning

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_DEFAULT_MAX_AGENTS` | The default limit on the agent count of a tenant, for the whole platform. The *effective limit* of a tenant is this value, unless an admin sets a limit for the tenant with `POST /v1/tenants/{id}/limits`. Provisioning and the autoscaler both stay within the effective limit. | `4` |
| `CLOACINA_INITIAL_AGENTS` | The agents provisioned (as `desired_count`) when a tenant is created, at most `min(initial_agents, default_max_agents)`. `0` turns this off. If it fails, the server logs a warning, and the tenant create still succeeds. | `1` |

### Actuator selection

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_FLEET_ACTUATOR` | The substrate on which the actuator reconciles the agent count of each tenant. `none`: actuation off. `docker`: for one user only (a laptop, one machine, development). It starts labelled `cloacina-agent` containers. The containers of all tenants share one Docker host and one network, with no namespaces, no network policies and no hardened pods, so it is not for several teams on one server. The server logs a warning at start when more than one tenant exists. `kubernetes`: scales a `cloacina-agent` Deployment for each tenant, in the namespace of the tenant. | `none` |
| `DOCKER_HOST` | **Docker actuator only.** The Docker daemon on which the server runs the agents and the builds. `unix:///<path>`: a Unix socket. `tcp://<host>:<port>`: a daemon that listens on TCP with no TLS. The traffic is plain text and has the agent keys and the database URL of the builds, so use it only on a private network. Each other value (also `ssh://`, `npipe://`, `http://` and an empty value) stops the server at start. | `unix:///var/run/docker.sock` |
| `DOCKER_TLS_VERIFY` | **Docker actuator only.** The actuator does not support TLS to the Docker daemon. With a `tcp://` address and a value here, the server does not start. | None |
| `CLOACINA_AGENT_IMAGE` | The agent image that the actuator runs for each tenant. | `cloacina-agent:latest` |
| `CLOACINA_AGENT_SERVER_URL` | The server URL that each agent gets as `CLOACINA_SERVER` (where the agent registers). | `http://server:8080` |
| `CLOACINA_AGENT_NETWORK` | **Docker actuator only.** The Docker network of each agent container, so that the agent can reach the server (for example the compose network). Not set: the network of the Docker daemon. | None |
| `CLOACINA_AGENT_LOG_FORMAT` | Format of the log lines of the agents that the actuator starts: `text` or `json`. One value for every tenant and pool. For `json`, the actuator sets `CLOACINA_AGENT_LOG_FORMAT=json` on each agent that it starts. For `text`, it sets nothing. Another value stops the server at start, with any actuator. The Kubernetes actuator applies a change at its next reconcile, which rolls the agent pods. The Docker actuator applies it to the containers that it starts after the change. The chart sets it from `fleet.agentLogFormat`. The tenant compilers have no log format setting. | `text` |

The actuator makes a `read` API key for the tenant and gives it to the agents
as `CLOACINA_API_KEY`. The Docker actuator makes one key for each container.
The Kubernetes actuator makes one key for each tenant in a `Secret`, and makes
a new one at a scale-up.

#### Kubernetes agent pods

The **Kubernetes actuator** reads these variables and applies them to every
`cloacina-agent` pod that it makes. They are the defaults of the server. The
settings of an [agent pool](../../explanation/service/execution-agent-fleet/#agent-pools)
replace the image and the four resource values for that pool. The chart sets
them from `fleet.agentResources` and `fleet.networkPolicy` when
`fleet.actuator=kubernetes`.

Agent pods run as non-root (uid and gid `10001`), with
`readOnlyRootFilesystem`, no capabilities and `seccompProfile: RuntimeDefault`.
They pass PodSecurity `restricted`. They have **no httpGet probes**: the agent
is a WebSocket client with no health endpoint. The server tracks liveness
through heartbeats.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_AGENT_CPU_REQUEST` | CPU request of each agent pod. | `250m` |
| `CLOACINA_AGENT_MEMORY_REQUEST` | Memory request of each agent pod. | `256Mi` |
| `CLOACINA_AGENT_CPU_LIMIT` | CPU limit of each agent pod. | `1` |
| `CLOACINA_AGENT_MEMORY_LIMIT` | Memory limit of each agent pod. The agent has a CPython interpreter (PyO3) and unpacks a `workflow/` and `vendor/` tree, so the default is large enough for Python workflows. | `1Gi` |
| `CLOACINA_FLEET_NETWORK_POLICY` | Install a `NetworkPolicy` for the agents of each tenant: deny all ingress, allow egress to DNS and to the server only. `false`, `0`, `no` or `off` turn it off. It is a second layer only: the access checks of the server are the tenant boundary. | `true` |
| `CLOACINA_SERVER_NAMESPACE` | The namespace of `cloacina-server`, which the egress rule of the NetworkPolicy allows. With the policy on, the server does not start without this and `CLOACINA_SERVER_POD_SELECTOR`. It also does not start when its RBAC lacks `create`, `patch` or `delete` on `networkpolicies`. | None |
| `CLOACINA_SERVER_POD_SELECTOR` | The label selector of the server pods (`k=v,k=v`) that the egress rule of the NetworkPolicy allows. The chart sets the labels of the server pods, with `app.kubernetes.io/component=server`. | None |
| `CLOACINA_SERVER_PORT` | The port of the server pods that the egress rule of the NetworkPolicy opens. | `8080` |
| `CLOACINA_FLEET_NAMESPACE_PREFIX` | The first part of the name of each tenant namespace: lower-case letters, digits and `-`, 40 characters or fewer, with `-` at the end. It does not start with `-` or `kube-`. Another value stops the server at start. Two deployments in one cluster need two prefixes (see [Two deployments in one cluster](../../how-to/service/deploying-to-kubernetes/#two-deployments-in-one-cluster)). | `cloacina-tenant-` |
| `CLOACINA_FLEET_DNS_NAMESPACE` | The namespace of the cluster DNS service. The NetworkPolicy allows UDP and TCP port 53 egress to it, so that agents can resolve the name of the server. | `kube-system` |

#### A compiler for each tenant

With an actuator and `CLOACINA_TENANT_COMPILERS=true`, the server starts one
`cloacina-compiler --build-id` for each package to build. It is a Kubernetes
Job or a Docker container that ends after the build. See
[Run cloacina-compiler in Production](../../how-to/service/running-the-compiler/#compilers-the-server-makes).
Rows marked (K8s) apply to the Kubernetes actuator only.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_TENANT_COMPILERS` | Run the builds of each tenant as Kubernetes Jobs or Docker containers. | `false` (the chart sets `true` with `fleet.actuator=kubernetes`) |
| `CLOACINA_TENANT_COMPILER_IMAGE` | The compiler image. | `cloacina-compiler:latest` |
| `CLOACINA_TENANT_COMPILER_DATABASE_URL` | Where the tenant compilers reach the database: host, port, database and parameters. The compilers do not use its user and password: each build connects as the build role of its tenant, `<tenant>$build$<database>`, with a password that the server sets when the tenant has no live build. | The URL of the server |
| `CLOACINA_TENANT_COMPILER_CARGO_FLAGS` | The full cargo flag list of a build, separated by spaces (the `--cargo-flags-replace` of the compiler). Empty keeps `build --release --lib --frozen --offline`. | empty (the chart sets `build --release --lib --locked`) |
| `CLOACINA_TENANT_COMPILER_VENDOR_DIR` | `--vendor-dir`: a cargo home in the compiler image. | None |
| `CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH` | `--allow-local-path`: the folders of the compiler image from which a package can use a provider or a crate by an absolute path, separated by commas. See [Allow a local folder](../../how-to/service/running-the-compiler/#6-allow-a-local-folder). | None: the build refuses an absolute path |
| `CLOACINA_TENANT_COMPILER_DEV_WORKSPACE` | `--dev-workspace`: a Cloacina workspace in the image. Development only. | None |
| `CLOACINA_TENANT_COMPILER_TARGET_DIR` | `--cargo-target-dir`, an absolute path, with the cache `none`. With the cache `volume`, the target folder is `/var/cloacina/cache/target/<package name>`. | `/workspace/target` |
| `CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S` | `--build-timeout-s`. | None (the `600` of the compiler) |
| `CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM` | `--build-rlimit-mem`: the address space limit of each process of a build, in bytes or with the suffix `K`, `M` or `G`. A value that the compiler does not read stops the server at start. | `8G` |
| `CLOACINA_TENANT_COMPILER_MAX_BUILDS` | The maximum number of live builds in the cluster, for all tenants. One tenant has 4 live builds at most. | `16` |
| `CLOACINA_TENANT_COMPILER_CPU_REQUEST` | (K8s) CPU request of the build container. | `1` |
| `CLOACINA_TENANT_COMPILER_MEMORY_REQUEST` | (K8s) Memory request of the build container. | `4Gi` |
| `CLOACINA_TENANT_COMPILER_CPU_LIMIT` | (K8s) CPU limit of the build container. The build gets `CARGO_BUILD_JOBS` set to this limit, rounded up. | `2` |
| `CLOACINA_TENANT_COMPILER_MEMORY_LIMIT` | (K8s) Memory limit of the build container. | `6Gi` |
| `CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST` | (K8s) The cap of the CPU request that a package may declare in `[metadata.build]`. An upload over it is refused. | The default (`_CPU_REQUEST`) |
| `CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST` | (K8s) The cap of the memory request that a package may declare in `[metadata.build]`. An upload over it is refused. | The default (`_MEMORY_REQUEST`) |
| `CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT` | (K8s) The cap of the CPU limit that a package may declare in `[metadata.build]`. An upload over it is refused. | The default (`_CPU_LIMIT`) |
| `CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT` | (K8s) The cap of the memory limit that a package may declare in `[metadata.build]`. An upload over it is refused. | The default (`_MEMORY_LIMIT`) |
| `CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S` | (K8s) The cap of `timeout_s` in `[metadata.build]`, in seconds. An upload over it is refused. | The default (`_BUILD_TIMEOUT_S`) |
| `CLOACINA_TENANT_COMPILER_CACHE_SIZE` | (K8s) Size limit of each cache `emptyDir` (cargo home, target folder) with the cache `none`. | `8Gi` |
| `CLOACINA_TENANT_COMPILER_HARDENED` | (K8s) Pod hardening: uid `10001`, read-only root filesystem, no capabilities, and writable paths on `emptyDir` volumes. `false` runs the image as it is built. | `true` |
| `CLOACINA_TENANT_COMPILER_EGRESS` | (K8s) Crate egress in the NetworkPolicy of the build pods: `internet` (TCP 443 to public IPv4 addresses), `all`, or `none`. | `internet` |
| `CLOACINA_TENANT_COMPILER_EGRESS_CIDRS` | (K8s) More egress CIDR blocks, separated by commas, on all ports. | None |
| `CLOACINA_TENANT_COMPILER_DATABASE_CIDRS` | (K8s) CIDR blocks of the database, separated by commas. Empty allows the database port to all destinations. | None |
| `CLOACINA_TENANT_COMPILER_CACHE` | The build cache: `volume`, `none` or `sccache`. `volume`: on Kubernetes, a PersistentVolumeClaim `cloacina-compiler-cache` for each tenant, in the tenant namespace, for the cargo home, a target folder for each package name and the `uv` cache (hardened pods only); on Docker, the named volume `cloacina-compiler-cache-<deployment>-<tenant>`. The server makes the claim at the first build, keeps it, and deletes it with the tenant. `none`: each build starts with empty caches. `sccache`: sccache keeps the compiled dependencies in an S3-compatible bucket (`CLOACINA_TENANT_COMPILER_SCCACHE_*`), and the cargo home and the target folder start empty. `sccache` needs single trust, or the server stops at start. | `volume` |
| `CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE` | (K8s) Access mode of the claim: `ReadWriteOnce` or `ReadWriteMany`. With `ReadWriteOnce`, the build pods of a tenant run on one node. | `ReadWriteOnce` |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE` | (K8s) Requested size of the claim, a storage quantity above zero. A claim that exists keeps its size. | `20Gi` |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS` | (K8s) Storage class of the claim. Not set: no `storageClassName`, so the default class of the cluster. | None |
| `CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET` | The bucket of the cache `sccache`. The server stops at start without it. Use `sccache` only with single trust: all tenants use one key, and the build code of a tenant can read it. | None |
| `CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT` | The URL of an S3-compatible store, with `http://` or `https://`. Not set: AWS S3. | None |
| `CLOACINA_TENANT_COMPILER_SCCACHE_REGION` | The region of the bucket. Necessary without an endpoint. | `auto` with an endpoint |
| `CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX` | The key prefix. The builds of a tenant write under `<prefix>/<tenant>/`. | `cloacina` |
| `CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID` | The access key of the bucket. On Kubernetes, the server copies it into the Secret `cloacina-compiler-sccache` of each tenant namespace. With Docker, it is in the environment of the container. | None |
| `CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY` | The secret key of the bucket, as the access key. | None |
| `CLOACINA_TENANT_COMPILER_HOME_SIZE` | (K8s) Size limit of the home volume of a hardened build pod, where the build folder is. | `4Gi` |
| `CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS` | The platforms for which the tenant compilers vendor Python dependencies, separated by commas. The compiler gets it as `CLOACINA_COMPILER_PYTHON_PLATFORMS`. A platform that the compiler does not know stops the server at start. | None (the `aarch64-linux`, `x86_64-linux` of the compiler) |
| `CLOACINA_TENANT_COMPILER_PYTHON_VERSION` | The Python version of the wheels, `major.minor`. The compiler gets it as `CLOACINA_COMPILER_PYTHON_VERSION`. | None (the `3.11` of the compiler) |
| `CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL` | The package index of the builds of the tenant `public`. On Kubernetes, another tenant never gets it: it sets its own index as a package source (`cloacinactl tenant package-source`). The Kubernetes actuator writes it into the package sources Secret `cloacina-package-sources` of the `public` namespace (key `python-index-url`) when `public` sets no index of its own. Only the fetch container of a build reads it (CLOACINA-T-1484). It is never in the pod spec. The Docker actuator sets it in the environment of the container. | None (PyPI) |
| `CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR` | A folder of wheels in the compiler image, an absolute path. The compiler gets it as `CLOACINA_COMPILER_PYTHON_WHEEL_DIR`. | None |
| `CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE` | No network for Python builds. The compiler gets it as `CLOACINA_COMPILER_PYTHON_OFFLINE`. With `CLOACINA_TENANT_COMPILER_HARDENED` on, it needs `CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR`, or the server does not start: the `uv` cache of the pod is empty at each start. | `false` |
| `CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR` | The `uv` cache folder, an absolute path. The compiler gets it as `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR`. | None (hardened pod: `/var/cloacina/cache/uv` on the cache claim, or `/var/cloacina/uv-cache`, its own volume, with no claim) |
| `CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE` | (K8s) Size limit of the `uv` cache `emptyDir` of a hardened build pod with no cache claim. | `4Gi` |

The Kubernetes actuator writes the NetworkPolicy of the build pods when
`CLOACINA_FLEET_NETWORK_POLICY` is on, and uses `CLOACINA_FLEET_DNS_NAMESPACE`.
The Docker actuator attaches each build container to `CLOACINA_AGENT_NETWORK`.

The server can have an extra CA file (`CLOACINA_EXTRA_CA_BUNDLE`). Then the
fetch container of a build Job writes one CA file for git, cargo and uv
(CLOACINA-T-1497). The file holds the CA store of the image, then the extra
CAs. The CA store is the file that `SSL_CERT_FILE` of the compiler names, or
the store of the distribution, for example
`/etc/ssl/certs/ca-certificates.crt`.

### Autoscaler

The autoscaler is one control loop. A Postgres advisory lock selects the one
replica that runs it. At each tick, the loop does two steps:

1. It sets the agent count of each [agent pool](../../explanation/service/execution-agent-fleet/#how-a-pool-scales) of each tenant. The count comes from the waiting work that does not fit on the live agents of the pool. The loop packs the tasks by their CPU and memory requests. The count stays between the min and the max of the pool. A pool that is idle for `CLOACINA_AUTOSCALE_IDLE_S` goes back to its min.
2. It reconciles the actual count to the desired count through the actuator.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_AUTOSCALE` | Turns off **only** the autoscale step. `0`, `false`, `off` or `no` freeze the counts, so that operators set them by hand (provision API, pool `min_agents`). The reconcile step continues. | on (when the actuator is not `none`) |
| `CLOACINA_AUTOSCALE_IDLE_S` | Seconds that a pool must be idle (no task running, none waiting) before it goes back to its min. | `300` |
| `CLOACINA_AUTOSCALE_COOLDOWN_S` | The fewest seconds between two scale-downs of a pool. A scale-up does not wait. | `60` |
| `CLOACINA_AUTOSCALE_FLOOR` | The min of the pool `default` of each tenant. A tenant with an active poll trigger or a reactor keeps at least 1. | `0` |
| `CLOACINA_AUTOSCALE_INTERVAL_S` | How often the control loop ticks (both steps). `0` or a value that is not a number gives the default. | `30` |
| `CLOACINA_AGENT_DRAIN_SECONDS` | **Kubernetes actuator.** How long a managed agent drains on SIGTERM. Each agent gets it under the same name, and the `terminationGracePeriodSeconds` of the agent pods is this value plus 15. Not set: the default of the agent (25 s) and the default grace period of Kubernetes (30 s). A change rolls the agent pods once. | None |

See [Execution-Agent Fleet](../../explanation/service/execution-agent-fleet/)
for the concepts, and the [Tenant agent fleet](../http-api/#tenant-agent-fleet)
API for the limit and provision routes of each tenant.

---

## Compiler

These variables of `cloacina-compiler` have no flag. The other variables are on
[Compiler Flags](../compiler-flags/).

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_BUILDER_KEY` | The [builder key](../../how-to/service/security/manage-builder-keys/) that signs the builds: the base64 of 32 bytes. Make one with `openssl rand -base64 32`. The server sets it for the builds that it starts. The compiler does not start with a value that is not a key. The error does not show the value. | The key in the file of `--builder-key-file`, else the key in the home folder, which the compiler makes at its first start |
| `CLOACINA_AUTHOR_TRUST` | The public keys of the authors, as JSON. The server sets it for the builds that it starts, because the database role of a build cannot read the trusted keys. Do not set it for a compiler that you run yourself. | The trusted keys in the database |

## Workflows and Python

| Variable | Read by | Purpose | Default |
|----------|---------|---------|---------|
| `CLOACINA_VAR_<NAME>` | `cloacina::var` / `var_or` in Rust, `cloaca.var` / `var_or` in Python | A value that a workflow reads at runtime: a setting, a secret or a connection string. `var` fails when the variable has no value (`VarNotFound` in Rust, `KeyError` in Python). | None |
| `CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS` | The Python package loader | Seconds that the loader waits for the import of the module of a Python package. After this time, the loader stops the import and the load fails. A value that is not a positive whole number gives a warning in the log, and the loader uses `60`. The server with single trust, the agent and the describe step of the compiler load Python packages. | `60` |

Cloacina has no `CLOACA_*` environment variables. The Python module reads
some of the `CLOACINA_*` variables of the Rust engine.

The config values of a stream accumulator can refer to a variable with the
`{{ NAME }}` syntax (for example `broker = "{{ KAFKA_BROKER }}"`). When the
accumulator starts, the loader replaces each reference with the value of
`CLOACINA_VAR_<NAME>`. On a server without single trust the accumulator runs
in the worker of its reactor: the value comes from the agent's environment,
not the server's. If a variable has no value, the accumulator does not
start, and the log names the variables. The Rust function is
`cloacina::var::resolve_template`. See the
[Variable Registry how-to](../../how-to/embed/variable-registry/).

## Constructor Providers

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_PROVIDER_PATH` | The folder of unpacked provider packages for a `constructor!(from = "name[@version]")` reference. The order is: a path set in code for the whole process, then this variable, then the `providers` folder of the current working folder. The Rust engine, the graph loader and the Python bindings (`cloaca.constructor(...)`) all read it. | `./providers` (in the current working folder) |

See [Consume a provider](../../how-to/constructors/consume-a-provider/) for how to package and resolve providers.

---

## Observability

| Variable | Purpose | Default |
|----------|---------|---------|
| `RUST_LOG` | The tracing filter, in the `EnvFilter` syntax of `tracing-subscriber`. The programs read it at start. The runner thread of the Python module (`cloaca.DefaultRunner`) reads it too. The `--verbose` flag sets `debug` in its place. See the note below. | `info` |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | The endpoint of the OTLP collector, for a `cloacina-server` built with the `telemetry` Cargo feature. With a value, the server adds the OpenTelemetry tracing layer and exports over gRPC (tonic). With none, the server adds no OpenTelemetry layer. | None (export off) |
| `OTEL_SERVICE_NAME` | The service name in the traces. | `cloacina` |

The code of `cloacina::dal`, `cloacina::database`, `cloacina::models`,
`cloacina::error` and `cloacina::context` is in the crate `cloacina-storage`, so
their log lines have a target that starts with `cloacina_storage::`. A filter for
such a module, for example `RUST_LOG=info,cloacina::dal=debug`, also sets the
level of those lines. A program that embeds `cloacina` and makes its own
subscriber must get its filter from `cloacina::logging::env_filter_from_env()`
or `cloacina::logging::env_filter(text)`, or name both targets.

The code of the agent fleet of the server is in the crate
`cloacina-server-fleet`. Its log lines have a target that starts with
`cloacina_server_fleet::`. On the server, a filter for the module, for example
`RUST_LOG=info,cloacina_server::actuator=debug`, also sets the level of those
lines.

The `trace` level of `RUST_LOG` writes task data to the log. On the server, it
writes the full outcome of each result from an agent: the output context of a
success, or the message of a failure. In every runner, it writes
the full error message of a failed task. At `info` and `warn`, an error
message is cut to 300 characters.

No environment variable turns `/metrics` on. See the
[Metrics Catalog](../metrics-catalog/).

## Tests and install

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_TEST_SCHEMA` | The PostgreSQL schema of the test fixture of the `cloacina` integration tests. Not set: the fixture makes a schema with a UUID name for each test session. Use it in CI to keep parallel runs apart. The fixture connects to the database of `CLOACINA_TEST_DATABASE_URL`, and does not read `DATABASE_URL`. | A new schema (`test_{uuid}`) |
| `CLOACINA_TEST_DATABASE_URL` | The PostgreSQL database of the `cloacina` integration tests and of the Python scenarios in `tests/python`. `angreal test integration` makes a database for each run and sets this variable. | `postgres://cloacina:cloacina@localhost:15432/cloacina` |
| `CLOACINA_REPO` | The GitHub repository that `scripts/install.sh` installs from (for example a fork). The version and the install folder are flags: `--version vX.Y.Z` and `--prefix DIR` (default `$HOME/.cloacina`). The script installs `cloacinactl` only. | `colliery-io/cloacina` |

## See Also

- [Server Flags](../server-flags/), [Compiler Flags](../compiler-flags/), [Agent Flags](../agent-flags/) and [cloacinactl Flags](../cloacinactl-flags/): each flag with its variable.
- [CLI Reference](../cli/): `config.toml` and the order of flag, variable and key.
- [Python API configuration](../python-api/configuration/).
