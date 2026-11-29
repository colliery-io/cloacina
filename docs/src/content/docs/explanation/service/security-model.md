---
title: "Security Model"
description: "Trust by deployment mode, the server's permissions, roles and route table, identity providers (API keys, local accounts, OIDC SSO), signature verification, the compiler threat model, and the limits of multi-tenant isolation."
sidebar:
  order: 35
---

Cloacina's security posture is **set by deployment mode, not by configuration**. The threat model the library handles in embedded / daemon mode is fundamentally different from the threat model the server handles, and the codebase treats them as two different products. This page is the operator-facing version of that distinction — what the system protects against in each mode, what it does not, and why.

The authoritative architectural decision lives in **CLOACI-A-0005** (Deployment-mode trust model). This page is the prose form.

## Trust by deployment mode

### Embedded library (in-process)

The `cloacina` crate linked into a Rust binary inherits that binary's trust boundary entirely. There is no auth layer, no signature verification, no multi-tenant isolation surface — the workflows are *the host application's code*. A workflow author here is the same person as the application author; an attacker who can replace a workflow can also replace the binary.

Threat-model posture:

- **In scope:** correctness and durability — workflow restarts, deferred-task semantics, atomic completes, claim/heartbeat coordination, deterministic finalization (CLOACI-I-0110).
- **Out of scope:** authentication, package authenticity, tenant isolation, signed-binary attestation.

Configuration is by API surface (`DefaultRunnerConfigBuilder`), not by privilege boundary. There is no "admin" vs "user" in embedded mode.

### Local daemon (`cloacinactl daemon`)

The daemon adds *packaging* (`.cloacina` cdylibs loaded from a watch directory) but is still single-operator. The operator owns the host, owns the watch directory, and owns the cdylibs. There is no remote upload surface; the daemon does not expose an HTTP API; the only external surface is a Unix-domain health socket on `~/.cloacina/daemon.sock`.

Threat-model posture:

- **In scope:** same as embedded, plus FFI-vtable invariants (`cloacina-workflow-plugin` magic-byte ABI hash check rejects mismatched cdylibs at load).
- **Out of scope:** untrusted package authors. The daemon assumes everything in the watch directory was put there by the operator.

The daemon does not require `/metrics`, does not require auth, and does not enforce signature verification — those are server concerns.

### Server (`cloacina-server` + `cloacina-compiler`)

The server is the **only** Cloacina mode with a low-trust posture. It assumes:

- Multiple independent tenants share the same Postgres instance.
- Multiple operators authenticate via API keys, self-managed local accounts, or OIDC single sign-on, at different privilege levels.
- Package authors may not be the same people as server operators.
- Package code is *not* trusted to be benign — the compiler-build pipeline is hardened (per CLOACI-I-0104) and signatures can be required at upload (CLOACI-I-0103).

This is where the threat model gets real, and the rest of this page is about what the server does to enforce it.

### Tenant code and the server process

On a server, tenant code runs only on the tenant's agents and in the tenant's compiler (CLOACINA-A-0019). The server process holds the admin database URL, the key that wraps every tenant's secrets, the bootstrap key, the OIDC client secret and, with the Kubernetes actuator, a service account that can create namespaces, Secrets and Deployments. So it runs no tenant code:

- **Packages load from their metadata document.** The tenant's compiler describes each package in a child process and stores the document ([the describe step](#the-describe-step-reading-a-packages-metadata)). The server registers the package's tasks, workflow, cron schedules, reactors and graph from that document. It opens no tenant library and imports no tenant Python module, so no load-time code and no module top level runs in it.
- **Every task goes to the agent fleet.** The executor is `fleet`. A task registered from the document has no code in the server: if anything asks the server to run it, it fails with a reason that names where it runs.
- **A graph firing runs on an agent.** The graph registered from the document has no code in the server. A firing that cannot be sent to an agent fails with a reason; the server does not run it.
- **`public` is a tenant like the others.** Its packages load the same way.
- **A package with no document does not load.** A package that is not described yet waits for its compiler; the workflow detail gives `not_loaded_reason`. A package its compiler could not describe has `describe_error` and does not load until it is built again.
- **The reactive layer is mostly data.** A reactor is a name, accumulators and a mode. An accumulator is code of the server picked by its type (`passthrough`, `batch`, `state`); the function an author decorates is not called. So reactors and graphs load from the document, Python ones too, and each graph firing goes to an agent.
- **A poll trigger's code runs on an agent of its tenant.** The server's scheduler decides a poll is due and sends a poll packet to an agent of the tenant; a worker process of the agent loads the package and calls the trigger, held to a memory limit and killed at the poll time limit, and the agent answers fire, with the trigger's context, or skip. The server fires the workflow on a fire. The server never calls the trigger. Each poll is one dispatch, and a tenant with a poll trigger keeps one agent running (see [the fleet page](../execution-agent-fleet/#poll-triggers-on-agents)).
- **A Python polling accumulator's poll function runs on an agent of its tenant** (CLOACINA-T-1156). The server keeps the accumulator: its timer, its last-output checkpoint and the send of each value to its reactor, on the replica that owns the reactor. At each interval it sends a poll packet to an agent of the tenant; a worker process of the agent imports the package and calls the poll function, and the agent answers its JSON value or no change. The server never calls the function. A poll with no answer emits nothing that interval. Each poll is one dispatch and needs a running agent (see [the fleet page](../execution-agent-fleet/#polling-accumulators-on-agents)).
- **A package whose code would have to run in the server is refused** (CLOACINA-T-1078). The compiler records the list in the document, and the server checks it again at load:
  - a stream accumulator whose provider is native: the provider is a library opened by the process that runs the accumulator;
  - a Python stream accumulator: its source runs where the accumulator runs;
  - a polling accumulator of a Rust package: it has no poll code in a package and would never emit.

  Such a package gets `build_status` `failed` with a reason that names the kind and the names, in `build_error`. It stays refused until a new version is uploaded. A package refused for a Python polling accumulator by a server of the release before CLOACINA-T-1156 stays refused too, until a new version is uploaded. A native provider that only a constructor-node task uses is not refused: that task runs on the tenant's agents, where the provider's grants are advisory. WASM providers are not refused.
- **Packages described by an earlier compiler** have a document of format 1. Their refusals are those of format 1: any bundled native provider, and any Python reactor, graph or accumulator. The compiler describes each one again on its pass (format 2), unless the server has refused it already.
- **Cron schedules** need no tenant code: the expression, the timezone and the policy are data.

The single-trust setting (`--single-trust`, `CLOACINA_SINGLE_TRUST`, chart `server.singleTrust`) turns this off, for a server whose every tenant is trusted as much as the server itself. With it the server opens each package's library and imports its Python module in its own process, as the daemon does, and `--default-executor default` runs tasks there. Every tenant's code then reaches what the server process holds. The server logs a warning at start when the setting is on. Without it the server refuses to start with `--default-executor default`. With single trust, a task that runs in the server process still reads only the secrets its package declares through `context.secret(...)`, but its code shares the process and the key that wraps every tenant's secrets, so that rule does not hold against code that reads the process memory.

## Server auth model

### API keys, bearer-token, and the cache

Every authenticated route under `/v1/*` requires an `Authorization: Bearer <key>` header. The full validation flow:

1. Extract the bearer token.
2. SHA-256 hash it.
3. Check the LRU auth cache (256 entries, 30-second TTL).
4. On miss, validate against the database; insert on success.
5. Inject an `AuthenticatedKey` into request extensions, carrying the key's `role` and tenant scope.

The cache is small and short-lived deliberately: it shaves the per-request DB hit at high throughput, but the 30-second TTL bounds how long a revoked key can keep working. A revocation clears the *entire* cache (not just the revoked entry), at the cost of a brief revalidation spike.

#### How fast a revocation reaches every replica

The cache is **per replica**. Each way a key is revoked sends a revocation notice (Postgres `NOTIFY cloacina_api_keys_revoked`):

- `DELETE /v1/auth/keys/{key_id}` and `DELETE /v1/tenants/{tenant_id}/keys/{key_id}`
- `POST /v1/auth/logout`
- `POST /v1/auth/refresh`: the rotated-out key, and the key it revokes when the account is no longer active or the login session is over (CLOACINA-T-1128)
- tenant delete, `DELETE /v1/tenants/{name}`: every key of the tenant (CLOACINA-T-1095)
- the fleet actuator, when it revokes agent keys: a stopped Docker container's key, and on Kubernetes the tenant's old key after a rotation or a replacement (CLOACINA-T-1083)

Every server listens and clears its whole key cache when a notice arrives, and again each time its listener connects. So:

> On the replica that handled the revocation, the key fails at once. On every other replica it fails as soon as the notice arrives. A replica whose listener is down refuses it after at most **30 seconds** (the TTL).

A notice that cannot be sent does not fail a key revoke, a logout or a refresh: the key is revoked in the database, a warning is logged, and other replicas refuse it within the TTL. Tenant delete answers `500` in that case, and a second delete sends it again.

An expiry sends no notice and needs none: each replica's key cache drops an entry whose `expires_at` has passed, so an expired key is refused on every replica at once. It is answered `401` with the code `key_expired`; an unknown or revoked key is answered `401` with the code `unauthorized`.

#### Key expiry

A key can have an expiry (`expires_at`). After it the key is refused on every route.

- **Keys a person creates.** `POST /v1/auth/keys` and `POST /v1/tenants/{tenant_id}/keys` take an optional `expires_at`, an RFC 3339 time in the future. There is no default: a key created with no `expires_at` does not expire. This holds for every role. The bootstrap key has no expiry.
- **Login keys** (local accounts and OIDC) expire after the session TTL; see [Session lifecycle](#session-lifecycle-mint-refresh-logout).
- **Agent keys of the Kubernetes actuator** expire 30 days after they are minted (`--agent-key-lifetime-days`). When 10 days are left (`--agent-key-rotate-days`), the next reconcile mints a new key for the tenant, writes it to the Secret `cloacina-agent-key`, and names it on every pool's pod template, so every pool's pods roll onto it. The agent does not ask for a key: the actuator rotates.
- **The old agent key is revoked only after the rollout.** The old pods hold the old key until Kubernetes replaces them. The actuator revokes it on the first reconcile after which every pool's rollout is complete: every replica runs the new pod template and is available, and no pod of the old template is left. Until then the old key stays valid; if a rollout never completes, the old key expires. This holds for every key replacement, also one for a key that was revoked or of the wrong role.
- **Agent keys of the Docker actuator** have no expiry. Each container has its own key, revoked when the container stops; the Docker actuator is for a single user.
- **Hand-started agents.** An agent logs the expiry of its key when it registers, and a warning when less than 10 days are left. The operator creates a new key of role `agent` before then and restarts the agent with it; see [Manage API Keys](../../../how-to/service/manage-api-keys/#keys-that-expire).

This is a deliberate trade, not an oversight:

- The bound is **short and fixed**. It cannot grow with load, replica count, or clock skew between replicas — the TTL is measured from the moment each replica cached the entry.
- The alternative — validating every request against the database — puts the auth path on the DB for every call on the hottest code path in the server.
- A cross-replica notice used in place of the TTL would fail open: if the channel breaks, revocation silently stops propagating and the window becomes unbounded rather than 30 seconds. The notice is sent in addition to the TTL, never in place of it.

Operationally: when you revoke a key in response to a *confirmed* compromise and need a hard cut-off without relying on the notice, wait 30 seconds before declaring the key dead, or restart the replicas (a fresh process has an empty cache).

To create, list, and revoke keys in practice, see [Manage API Keys](../../../how-to/service/manage-api-keys/).

### Roles and the platform admin flag

A key carries two pieces of authority: a **role** inside one tenant, and the **platform admin flag** (`is_admin`).

- A **role** is a named set of permissions. There are four, fixed in the server: `read`, `write`, `admin` and `agent`. The table below lists what each one holds.
  - `read`: list and inspect.
  - `write`: `read`, plus upload packages, run workflows, operate triggers, fire and pause reactors, inject into accumulators.
  - `admin`: `write`, plus the keys, local accounts, secrets, audit record and fleet size of its tenant.
  - `agent`: act as an execution agent, and nothing else. It cannot read the tenant's workflows, executions or events.
- The **platform admin flag** passes every tenant check and every platform route: create and delete tenants, the global key routes, agent limits, agent pools. It grants every permission except `agent.act`: a key with the flag cannot register as an agent or take an agent's stream. The bootstrap key made on first start has the flag. A platform admin makes another key with the flag through `POST /v1/auth/keys` with `"platform_admin": true` (`cloacinactl key create --platform-admin`): no tenant, role `admin`, no expiry. No other route makes one. The server refuses to revoke the last live platform admin key (`409`).

A key's role string that is not one of the four holds no permission: the key authenticates and every route answers `403`. The server logs each such key at start.

A key request names its role. `POST /v1/tenants/{tenant_id}/keys` and `POST /v1/auth/keys` answer `400` when the body has no `role` or an unknown one. A tenant `admin` can create a key of any of the four roles in its own tenant.

A local account and an OIDC mapping rule take `read`, `write` or `admin`. `agent` is for API keys only. The server does not start when a rule of `CLOACINA_OIDC_MAP` names another role.

`is_admin = false` with role `admin` is the key of a tenant's operator. Keep `is_admin = true` for the team that runs the platform.

### A key with no tenant

"No tenant" is not "admin". The all-tenant view comes from the `is_admin` flag only.

- The **bootstrap key** has no tenant and `is_admin = true`. It passes every check.
- `public` is a **tenant** like any other. A key of `public` carries the tenant `public`.
- A key with **no tenant and `is_admin = false`** is made only by an OIDC mapping rule for the tenant `_` (see [Configure OIDC SSO](../../../how-to/service/configure-oidc-sso/#what-a-_-rule-grants)). It has its session and no tenant's data:

| It can | It cannot |
|---|---|
| `GET /v1/auth/whoami` | reach a tenant route or a platform route |
| `POST /v1/auth/refresh`, `POST /v1/auth/logout` | see a computation graph, reactor or accumulator |
| `POST /v1/auth/ws-ticket` (the ticket carries the same scope) | inject into an accumulator; fire, pause or resume a reactor, over REST or WebSocket |
| | open the delivery WebSocket: `403`, so no operations stream (`ops_metrics:global`) and no execution events |

Its role (`read` / `write` / `admin`) does not change this. The agent routes (`/v1/agent/*`) need the role `agent`, so such a key gets `403` there. No route makes a key of role `agent` with no tenant: the server refuses to write one. A key row with no tenant and the role `agent` written straight into the database gets `403` `agent_no_tenant` from `POST /v1/agent/register`.

On the delivery WebSocket a connection belongs to the key's tenant. Only an `is_admin` key connects with no tenant, and only that connection receives the all-tenant operations snapshot.

### Authorization: permissions, roles and the route table

Authorization is one middleware in `cloacina-server`. The embedded library and the daemon have no such layer because they have no multi-tenant surface.

- **A permission** is one kind of action on one kind of resource, such as `workflows.read` or `keys.manage`.
- **Every route has one row** in a table in the code. The row names the scope, the permission the route needs, the credential it accepts and the audit row it writes.
- **The scope** is one of: `public` (no key), `platform` (the platform admin flag), `tenant in the path` (the key belongs to the tenant named by `{tenant_id}`, or has the flag), `caller's key` (the handler reads the tenant from the key).
- **The matcher** `evaluate(principal, scope, permission) -> Permit | Deny` runs on every request after authentication. It tests the scope, then whether the key's role holds the permission.

The WebSocket routes have rows like the REST routes. The upgrade request goes through the same middleware; it accepts a bearer key or a single-use ticket from `POST /v1/auth/ws-ticket`. No REST route accepts a ticket.

- `/v1/ws/accumulator/{name}` needs `accumulators.inject`: every frame is an inject.
- `/v1/ws/reactor/{name}` needs `graphs.read` to connect and read the state. A fire, pause or resume command needs `reactors.operate`; it is checked and audited when it arrives.
- `/v1/ws/delivery/{recipient}` needs the permission of the recipient's kind: `agent:<id>` needs `agent.act`, `exec_events:<id>` needs `executions.read`, `ops_metrics:global` needs `ops.read`. Any other kind is refused.

**A route with no row stops the server.** At start the server compares the routes it registered with the table, both ways. A route with no row, a row with no route, or a state-changing route whose row names no audit action is an error, and the server exits before it listens.

**The middleware writes the audit row** of a state-changing route after the handler answers, under the action its row names. A handler adds the target and the facts of the action; it cannot leave the row out. A refusal on an audited route writes a row with the outcome `denied`. The rows marked "none:" below write no audit row, for the reason given.

A principal also carries numeric limits. The one limit today is the highest priority it may set (0 is the highest): `write` may set 5 to 10, `admin` and the platform admin flag may set 0 to 10, `read` and `agent` may set none. The run route (`POST .../workflows/{name}/execute`) holds the [priority](../../priority/) a run asks for to this limit: a run that asks for more is not refused, it runs at the limit, and the answer, the server log, the audit event and `cloacina_priority_held_total` say so. A priority that a package declares in its code is held to what `write` may set.

Tenant-scoped keys' single permitted tenant is set at key creation and cannot be changed; cross-tenant access requires a separate key.

The two tables below are generated from the code (`crates/cloacina-server/src/routes/authz.rs`). A test fails when this page and the code differ.

<!-- authz-table:start (generated from crates/cloacina-server/src/routes/authz.rs; do not edit) -->

#### Permissions and roles

| Permission | Allows | `read` | `write` | `admin` | `agent` | Platform admin flag |
|---|---|---|---|---|---|---|
| `session.self` | Refresh, log out and read the role of the caller's own key | yes | yes | yes |  | yes |
| `ws.ticket` | Get a WebSocket ticket | yes | yes | yes | yes | yes |
| `workflows.read` | List and read packages, their source, versions, instances and backfills | yes | yes | yes |  | yes |
| `packages.publish` | Upload a package, activate a version, delete a version |  | yes | yes |  | yes |
| `workflows.operate` | Pause and resume a workflow; create and delete an instance |  | yes | yes |  | yes |
| `workflows.run` | Run a workflow by hand; create, cancel and retry a backfill |  | yes | yes |  | yes |
| `triggers.read` | List and read schedules and triggers | yes | yes | yes |  | yes |
| `triggers.operate` | Pause, resume and fire a trigger |  | yes | yes |  | yes |
| `executions.read` | List and read executions, their events and tasks; the `exec_events:<id>` stream | yes | yes | yes |  | yes |
| `graphs.read` | Read graphs, reactors and accumulators; connect to a reactor's WebSocket and read its state | yes | yes | yes |  | yes |
| `reactors.operate` | Fire, pause and resume a reactor |  | yes | yes |  | yes |
| `accumulators.inject` | Inject an event into an accumulator |  | yes | yes |  | yes |
| `ops.read` | The `ops_metrics:global` stream | yes | yes | yes |  | yes |
| `limits.read` | Read the tenant's agent limit | yes | yes | yes |  | yes |
| `pools.read` | Read the tenant's agent pools | yes | yes | yes |  | yes |
| `fleet.read` | Read the tenant's fleet view | yes | yes | yes |  | yes |
| `fleet.scale` | Provision and deprovision agents |  |  | yes |  | yes |
| `agents.read` | Read the agent roster |  |  | yes |  | yes |
| `keys.manage` | Create, list and revoke API keys |  |  | yes |  | yes |
| `accounts.manage` | Create, list and disable local accounts; reset a password |  |  | yes |  | yes |
| `secrets.manage` | Read secret metadata; create, rotate and delete secrets |  |  | yes |  | yes |
| `trusted_keys.manage` | Add, list and revoke the tenant's trusted package-signing keys |  |  | yes |  | yes |
| `audit.read` | Read the audit record |  |  | yes |  | yes |
| `agent.act` | Act as an agent: register, heartbeat, top up one-time keys, report a result, fetch packages; the `agent:<id>` stream |  |  |  | yes | no |
| `tenants.manage` | Create, list and delete tenants |  |  |  |  | yes |
| `compiler.read` | Read the compiler's status |  |  |  |  | yes |
| `limits.manage` | Set and clear a tenant's agent limit |  |  |  |  | yes |
| `pools.manage` | Set and delete an agent pool |  |  |  |  | yes |

#### Every route

| Method | Path | Scope | Permission | Audit |
|---|---|---|---|---|
| GET | `/health` | public | none | none (read) |
| GET | `/ready` | public | none | none (read) |
| GET | `/metrics` | public | none | none (read) |
| GET | `/openapi.json` | public | none | none (read) |
| POST | `/v1/auth/local/login` | public | none | `auth.login` |
| GET | `/v1/auth/oidc/login` | public | none | none (read) |
| GET | `/v1/auth/callback` | public | none | `auth.login` |
| POST | `/v1/auth/ws-ticket` | caller's key | `ws.ticket` | none: a ticket lives 60 seconds and changes nothing that lasts |
| POST | `/v1/auth/refresh` | caller's key | `session.self` | none: a refresh replaces the caller's key with one of the same scope |
| POST | `/v1/auth/logout` | caller's key | `session.self` | `auth.logout` |
| GET | `/v1/auth/whoami` | caller's key | `session.self` | none (read) |
| POST | `/v1/tenants` | platform | `tenants.manage` | `tenant.create` |
| GET | `/v1/tenants` | platform | `tenants.manage` | none (read) |
| DELETE | `/v1/tenants/{schema_name}` | platform | `tenants.manage` | `tenant.delete` |
| GET | `/v1/compiler/status` | platform | `compiler.read` | none (read) |
| GET | `/v1/audit` | platform | `audit.read` | none (read) |
| GET | `/v1/packages/needs-new-build` | platform | `workflows.read` | none (read) |
| POST | `/v1/auth/keys` | platform | `keys.manage` | `key.create` |
| GET | `/v1/auth/keys` | platform | `keys.manage` | none (read) |
| DELETE | `/v1/auth/keys/{key_id}` | platform | `keys.manage` | `key.revoke` |
| POST | `/v1/tenants/{tenant_id}/limits` | platform | `limits.manage` | `limit.set` |
| DELETE | `/v1/tenants/{tenant_id}/limits` | platform | `limits.manage` | `limit.clear` |
| PUT | `/v1/tenants/{tenant_id}/pools/{pool}` | platform | `pools.manage` | `pool.set` |
| DELETE | `/v1/tenants/{tenant_id}/pools/{pool}` | platform | `pools.manage` | `pool.delete` |
| GET | `/v1/tenants/{tenant_id}/audit` | tenant in the path | `audit.read` | none (read) |
| POST | `/v1/tenants/{tenant_id}/keys` | tenant in the path | `keys.manage` | `key.create` |
| GET | `/v1/tenants/{tenant_id}/keys` | tenant in the path | `keys.manage` | none (read) |
| DELETE | `/v1/tenants/{tenant_id}/keys/{key_id}` | tenant in the path | `keys.manage` | `key.revoke` |
| PATCH | `/v1/tenants/{tenant_id}/keys/{key_id}` | tenant in the path | `keys.manage` | `key.update` |
| POST | `/v1/tenants/{tenant_id}/accounts` | tenant in the path | `accounts.manage` | `account.create` |
| GET | `/v1/tenants/{tenant_id}/accounts` | tenant in the path | `accounts.manage` | none (read) |
| DELETE | `/v1/tenants/{tenant_id}/accounts/{account_id}` | tenant in the path | `accounts.manage` | `account.disable` |
| POST | `/v1/tenants/{tenant_id}/accounts/{account_id}/password` | tenant in the path | `accounts.manage` | `account.password_reset` |
| POST | `/v1/tenants/{tenant_id}/secrets` | tenant in the path | `secrets.manage` | `secret.create` |
| GET | `/v1/tenants/{tenant_id}/secrets` | tenant in the path | `secrets.manage` | none (read) |
| GET | `/v1/tenants/{tenant_id}/secrets/{name}` | tenant in the path | `secrets.manage` | none (read) |
| PUT | `/v1/tenants/{tenant_id}/secrets/{name}` | tenant in the path | `secrets.manage` | `secret.rotate` |
| DELETE | `/v1/tenants/{tenant_id}/secrets/{name}` | tenant in the path | `secrets.manage` | `secret.delete` |
| POST | `/v1/tenants/{tenant_id}/trusted-keys` | tenant in the path | `trusted_keys.manage` | `trusted_key.add` |
| GET | `/v1/tenants/{tenant_id}/trusted-keys` | tenant in the path | `trusted_keys.manage` | none (read) |
| DELETE | `/v1/tenants/{tenant_id}/trusted-keys/{key_id}` | tenant in the path | `trusted_keys.manage` | `trusted_key.revoke` |
| POST | `/v1/tenants/{tenant_id}/fleet/provision` | tenant in the path | `fleet.scale` | `fleet.provision` |
| POST | `/v1/tenants/{tenant_id}/fleet/deprovision` | tenant in the path | `fleet.scale` | `fleet.deprovision` |
| GET | `/v1/agents` | caller's key | `agents.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/limits` | tenant in the path | `limits.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/pools` | tenant in the path | `pools.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/pools/{pool}` | tenant in the path | `pools.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/fleet` | tenant in the path | `fleet.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/source` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/versions` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/instances` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/backfills` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/triggers` | tenant in the path | `triggers.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/triggers/{name}` | tenant in the path | `triggers.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/triggers/{name}/interface` | tenant in the path | `triggers.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/executions` | tenant in the path | `executions.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/executions/{exec_id}` | tenant in the path | `executions.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/executions/{exec_id}/events` | tenant in the path | `executions.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/executions/{exec_id}/tasks` | tenant in the path | `executions.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output` | tenant in the path | `executions.read` | none (read) |
| POST | `/v1/tenants/{tenant_id}/workflows` | tenant in the path | `packages.publish` | `package.upload` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate` | tenant in the path | `packages.publish` | `package.activate` |
| DELETE | `/v1/tenants/{tenant_id}/workflows/{name}/{version}` | tenant in the path | `packages.publish` | `package.delete` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/pause` | tenant in the path | `workflows.operate` | `workflow.pause` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/resume` | tenant in the path | `workflows.operate` | `workflow.resume` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/instances` | tenant in the path | `workflows.operate` | `instance.create` |
| DELETE | `/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}` | tenant in the path | `workflows.operate` | `instance.delete` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/execute` | tenant in the path | `workflows.run` | `workflow.run` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/backfills` | tenant in the path | `workflows.run` | `backfill.create` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/cancel` | tenant in the path | `workflows.run` | `backfill.cancel` |
| POST | `/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry` | tenant in the path | `workflows.run` | `backfill.retry` |
| POST | `/v1/tenants/{tenant_id}/executions/{exec_id}/cancel` | tenant in the path | `workflows.run` | `execution.cancel` |
| POST | `/v1/tenants/{tenant_id}/triggers/{name}/pause` | tenant in the path | `triggers.operate` | `trigger.pause` |
| POST | `/v1/tenants/{tenant_id}/triggers/{name}/resume` | tenant in the path | `triggers.operate` | `trigger.resume` |
| POST | `/v1/tenants/{tenant_id}/triggers/{name}/fire` | tenant in the path | `triggers.operate` | `trigger.fire` |
| GET | `/v1/health/accumulators` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/reactors` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/reactors/{name}/fires` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/reactors/{name}/fires/timeseries` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/reactors/{name}/interface` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/accumulators/{name}/interface` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/graphs` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/health/graphs/{name}` | caller's key | `graphs.read` | none (read) |
| POST | `/v1/health/reactors/{name}/fire` | caller's key | `reactors.operate` | `reactor.fire` |
| POST | `/v1/health/accumulators/{name}/inject` | caller's key | `accumulators.inject` | `accumulator.inject` |
| GET | `/v1/ws/accumulator/{name}` | caller's key | `accumulators.inject` | `accumulator.connect` |
| GET | `/v1/ws/reactor/{name}` | caller's key | `graphs.read` | none (read) |
| GET | `/v1/ws/delivery/{recipient}` | caller's key | by recipient | none (read) |
| POST | `/v1/agent/register` | caller's key | `agent.act` | `agent.register` |
| POST | `/v1/agent/heartbeat` | caller's key | `agent.act` | none: one every few seconds for each agent |
| POST | `/v1/agent/keys` | caller's key | `agent.act` | `agent.keys` |
| POST | `/v1/agent/result` | caller's key | `agent.act` | none: one for each task; the execution history holds the outcome |
| POST | `/v1/agent/undecodable` | caller's key | `agent.act` | none: one for each refused packet; the execution history holds the outcome |
| GET | `/v1/agent/artifact/{digest}` | caller's key | `agent.act` | none (read) |
| GET | `/v1/agent/source/{digest}` | caller's key | `agent.act` | none (read) |
| GET | `/v1/agent/python-vendor/{digest}` | caller's key | `agent.act` | none (read) |
| GET | `/v1/agent/providers/{digest}` | caller's key | `agent.act` | none (read) |

<!-- authz-table:end -->

### Upgrading from a version with three roles

- **Agents need a key of role `agent`.** A managed agent gets one: on its next reconcile the fleet actuator mints an `agent` key for the tenant, moves the agents to it, and revokes the keys it minted before. On Kubernetes the tenant's agent Deployments roll once. An agent started by hand on a `read`, `write` or `admin` key gets `403` on `POST /v1/agent/register`. Create a key with `"role": "agent"`, restart the agent with it, and revoke the old key. Each refused register is in the audit record as `agent.register` with the outcome `denied` and the key's name.
- **`read` no longer fires or injects.** `POST /v1/health/reactors/{name}/fire`, `POST /v1/health/accumulators/{name}/inject`, the accumulator WebSocket, and the fire, pause and resume commands of the reactor WebSocket need `write`.
- **A key request needs a role.** A request with no `role` made an `admin` key; it now answers `400`.
- **An unknown role grants nothing.** A stored key or local account whose role is not one of the four read as `read`; it is now refused on every route.
- **The bootstrap key cannot act as an agent.**

### Upgrading to agent key expiry

- **Kubernetes agents move to an expiring key once.** A tenant's agent key from before has no expiry. On its first reconcile after the upgrade the actuator mints a key that expires, and every pool's agent Deployment rolls once. The old key is revoked when every pool's rollout is complete. Every key the actuator mints from then on expires and is rotated.
- **An old key stays valid until the rollout is complete.** Before, the actuator revoked the old key as soon as it had applied the Deployments, while old pods still used it. Now it waits for every pool's rollout.
- **Docker keys, keys a person created, and the bootstrap key** do not change: they have no expiry.
- **A client that reads the `401` code** sees `key_expired` for an expired key, also a login key past its TTL, where it saw `unauthorized` before.
- **No migration.** The `api_keys.expires_at` column exists already.

### Authenticating: identity providers

A bearer key is always the *subject* the matcher evaluates, but there are three ways to obtain one:

1. **API keys** — created directly by an admin (`POST /v1/tenants/{t}/keys`, or the global surface for `is_admin`). Long-lived, no expiry, shown once at creation.
2. **Local accounts (self-managed, no IdP)** — username/password accounts a tenant-admin provisions under `/v1/tenants/{t}/accounts`. Passwords are hashed with **argon2id**; accounts are unique per `(tenant, username)`. `POST /v1/auth/local/login` validates the credentials and **mints a short-TTL bearer key**. This is the path for deployments that don't want to run an IdP.
3. **OIDC single sign-on** — when the server is configured with an issuer (`CLOACINA_OIDC_*`), `/v1/auth/oidc/login` runs the authorization-code + PKCE flow. The callback validates the ID token (JWKS signature, `iss` / `aud` / `exp`, nonce), maps the validated identity to one or more `{tenant, role}` memberships through a **god-owned allowlist** (group / email-domain / subject → tenant + role), and mints a scoped key per membership. An identity that matches no rule is denied.

In every case the result is an ordinary bearer key; authorization does not care how it was minted. Whether a key came from a paste, a password, or an IdP is invisible to the matcher.

### Session lifecycle: mint, refresh, logout

Minted keys (local + OIDC) carry an `expires_at` and an `issued_via` provenance (`local:<account_id>` or `oidc:<issuer>:<sub>`). Directly-created API keys have no provenance, and an expiry only when their creator gave one ([Key expiry](#key-expiry)).

- **Refresh** — `POST /v1/auth/refresh` mints a fresh key and revokes the old one. For a local account it first checks that the account is still active. For an OIDC login it runs the current allowlist on the claims stored at login, and once an hour it reads the groups again at the IdP when the IdP gave a refresh token (see [What bounds an OIDC session](#what-bounds-an-oidc-session)). The UI calls this silently before a key's TTL lapses, so a session survives without storing a long-lived credential in the browser. Refresh is *authenticated*: it presents the current, still-valid key. A key that has already lapsed cannot be refreshed — the browser must sign in again, which is why the UI refreshes on a timer rather than on demand.
- **Logout** — `POST /v1/auth/logout` revokes the caller's key, deletes the server-side login session, and sends the revocation notice, so every replica clears its auth cache.

A refreshed key keeps the tenant of the key it replaces, and its role comes from the server's own records, never from anything the caller sends: the stored key for a local account, the current allowlist run on the stored login claims for OIDC. The mint path takes no `is_admin` argument at all, so god-mode remains unreachable through any login flow.

#### What bounds an OIDC session

Each OIDC sign-in opens a **server-side login session** with an absolute deadline (`CLOACINA_OIDC_SESSION_MAX_AGE_S`, default 8 hours). Refresh rotates the 15-minute key inside that window; it never extends the deadline. Past it, refreshing fails and the user goes through the full OIDC flow again — which re-checks the identity at the IdP *and* re-resolves the current allowlist.

The login session stores the login's claims (`sub`, `email`, `email_verified`, `groups`). Each refresh runs the current `CLOACINA_OIDC_MAP` on them: a lower role applies to the new key, and a tenant the identity no longer maps to ends that session. The map is read at start, so a map change applies without downtime: a rolling restart, then live sessions follow at their next refresh. Sessions opened before this release have no stored claims and keep their role to their deadline.

When the IdP gave a refresh token at login and `CLOACINA_SECRET_KEK` is set, the server keeps that token in `oidc_sessions.refresh_enc`, AES-256-GCM with associated data `cloacina:oidc-refresh:v1:<login_id>`, so it decrypts only for its own login. Once per `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S` (default one hour) one refresh of the login spends it at the token endpoint and reads the groups again. The IdP is on the path once an hour per login, not at every refresh.

- The IdP refuses the token: the session ends.
- The IdP cannot be reached: the session keeps its last claims and runs to its deadline, with a warning in the log.
- No refresh token, or no KEK: the groups are read at login only, and the deadline bounds a group removal. Lower `CLOACINA_OIDC_SESSION_MAX_AGE_S` (for example `3600`) for a tighter bound.

Disabling a local account or revoking the key cuts a session off immediately, subject to the 30-second cross-replica window above.

OIDC in-flight login state (the `state` / nonce / PKCE verifier between the redirect and the callback) and the login session itself both live in Postgres, so refresh and the callback can land on any replica — no sticky sessions.

### Brute-force defense on password login

`POST /v1/auth/local/login` is unauthenticated by construction and is the one endpoint where an attacker can guess. Argon2id makes each guess expensive *for the server*; it does nothing to limit how many guesses an attacker gets. Failed attempts are therefore counted and locked out.

Counters are **two independent scopes**, and an attempt is refused if either is locked:

| Scope | What it catches | Default threshold |
|-------|-----------------|-------------------|
| Username (per tenant) | an attacker rotating source addresses against one account | 5 consecutive failures |
| Source address | one host spraying many usernames, none of which alone trips | 50 consecutive failures |

Neither scope alone is sufficient — username-only lets a single host walk an entire user list, address-only is defeated by a proxy pool — and a combined `(username, address)` key is worse than either, because it resets for every new source address. The address threshold is an order of magnitude looser so a shared-NAT office does not lock itself out over a handful of typos.

Once locked, the endpoint returns **`429` with a `Retry-After` header** and refuses the attempt *before* checking the password, so a correct guess during the window does not get in. The window is exponential (30 seconds, doubling per further failure, capped at 15 minutes) and lifts by itself — no operator unlock. A successful login clears the username counter, so a legitimate user who eventually remembers their password does not stay one strike from a lockout. Counters idle for 15 minutes are forgotten.

The response never reveals whether an account exists: failures against unknown usernames are counted exactly like real ones (so the `429` arrives on the same attempt either way), and an unknown username pays the same argon2id cost as a wrong password so the two cannot be told apart by timing.

Lockouts emit the `auth.login.lockout` audit event (once per lock, not once per refused attempt) and increment `cloacina_auth_login_lockouts_total{scope}`; every attempt increments `cloacina_auth_login_attempts_total{outcome=ok|denied|throttled}`.

Counters are stored in Postgres, not in each replica's memory, so a lockout is enforced by every replica — an attacker cannot escape one by reconnecting through the load balancer. If the throttle store itself errors, the request is allowed through to the ordinary password check: the throttle is a mitigation, and a database blip must not become a platform-wide lockout.

Tuning knobs: `CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD`, `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD` (`0` disables the address scope), `CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S`, `CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S`.

> **Behind a reverse proxy**, the socket peer is the proxy for *every* user, so the address scope collapses into one counter covering the whole deployment. Either set `CLOACINA_TRUST_PROXY_HEADERS=1` — only safe when the proxy *overwrites* `X-Forwarded-For` rather than appending to a client-supplied value — so real client addresses are used, or set `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD=0` and rely on the username scope. `X-Forwarded-For` is not trusted by default because an unauthenticated caller controls it outright: believing it would let an attacker mint a fresh address identity per request and forge failures against someone else's.

### Multi-tenant individuals

The tenant is the isolation boundary, and a bearer key is always scoped to exactly one tenant — there is **no multi-tenant subject**. An individual who belongs to several tenants holds **one scoped key per tenant** and switches between them in the UI's tenant switcher. Both identity paths populate this:

- **Local:** the person has a separate account per tenant (`alice` in `acme` and `alice` in `public` are independent rows with their own passwords and roles).
- **OIDC:** a single sign-on resolves to the *set* of memberships the allowlist grants; the server mints a key per tenant and the UI shows a picker.

Object- or workflow-level authorization *within* a tenant is a deliberate non-goal — to isolate a sensitive set of work, spin up a separate tenant. That choice is what lets authorization stay a single, coarse, URL-derivable route table rather than a per-row policy engine.

### Bootstrap key invariants

The first server startup is a chicken-and-egg situation — there's no key yet, and you need a key to create one. Cloacina solves it by **making an `is_admin` bootstrap key at a start when no live platform admin key exists**: no unrevoked, unexpired key with `is_admin = true`. Tenant keys do not count. The server writes the plaintext to `bootstrap-key` in its home (`~/.cloacina/bootstrap-key`, mode 0600).

- The file is written at each bootstrap, over an older file. A start that finds a live platform admin key writes nothing.
- The database holds only a hash of the key. A lost file cannot be read back from it.
- With `--bootstrap-key` (or `CLOACINA_BOOTSTRAP_KEY`) the server uses that value for the key and writes it to the file as well. A value that was used before cannot be used again, even after a revoke: the start fails and says to set a new value.
- In the Helm chart the home is an `emptyDir`: the file is lost when the pod restarts. Read it from the pod that logged `Bootstrap admin key written`, or pin the key in a Secret (`apiKeySecretRef`), then rotate it.

Rotate the bootstrap key after the first start: make a second platform admin key, store it, and revoke the bootstrap key. No restart is needed. If every platform admin key is lost, revoke the admin rows in the database and restart: the bootstrap runs again and tenant keys keep working. [Configure a multi-tenant deployment](../../../how-to/service/configure-multi-tenant-deployment/#5-rotate-the-bootstrap-key) gives the steps.

## Package signature verification

### What it is, why it's optional

When the server is started with `--require-signatures`, every package upload runs through cryptographic signature verification before the package is registered. The signature comes with the archive, as a field of the upload. The verification:

1. Checks that the signature was made for the uploaded bytes.
2. Looks the signer's key up in the trusted keys of the tenant in the path, then in the trusted keys of the server-wide org if `--verification-org-id` is set.
3. Verifies the signature against the trusted public key.
4. Stores the signature in the tenant's schema, with the org whose key list held the signer.
5. Logs the outcome (success or failure) to the audit log with the package fingerprint.

There is no soft-fail path: an upload with no signature, or signed by a key that neither list holds live, is refused.

**The private key stays with the publisher.** A publisher signs on its own machine (`cloacinactl package pack --sign`, `package publish --sign`) with a key file that only its owner can read. The server receives the archive and the signature and holds public keys only. A breach of the server gives an attacker no key that signs packages.

**The check runs again at load.** With `--require-signatures`, the runner of each tenant verifies a package when it loads it: a signature stored for the tenant's org or the server-wide org, a live trusted key of one of the two, and a signature that verifies. A row in the tenant's tables is not enough: a caller that can write a tenant's schema cannot make a package load without a signature by a trusted key. The trusted keys are in the admin schema; a tenant's database user is granted its own schema only.

**A revoke unloads.** A revoked key signs no new upload from the moment of the revoke. With `--require-signatures`, it also stops the loaded packages it signed (CLOACINA-T-1119). Each replica learns of a revoke without a notice: on each reconciler pass it reads the count and the latest revoke time of the revoked trusted keys of the tenant's org, the server-wide org and each child org they trust through a trust ACL, and of the revoked trust ACLs of the two orgs, from the admin schema (CLOACINA-T-1151). A revoke made through a route or through the library moves it alike. When it moved, the replica checks each loaded package again, against the hash its load check computed, and the live keys:

- A package with a valid signature by a live trusted key keeps running.
- A package with none left starts no new run on any replica. The first replica to see it sets that version's build status to `failed`, with the key's fingerprint in the build error, so no replica lists it and agents no longer fetch its code. Each replica cancels the version's runs that had not ended (`Cancelled`, the error names the fingerprint) and unloads the package with its schedules. The longest time from the revoke to the effect on every replica is about two reconciler passes: 10 seconds with the default interval of 5 seconds.
- The refusal stays on that version, and one `package.signer_revoked` audit row records it. The way back is a new version signed by a live key.
- A check that cannot run (a database error) refuses nothing; it runs again at the next pass.

A revoke is an outage of each package it signed that has no other valid signature, by design: an operator signs those packages with another trusted key before the revoke, or accepts the outage. A revoke of a trust ACL is an outage the same way, of each package whose only valid signatures were by keys of the child org.

Trust is **per tenant**. Each tenant has its own trusted keys, and its `admin` adds and revokes them (`cloacinactl trusted-key`, or the `/v1/tenants/{tenant_id}/trusted-keys` routes); a platform admin can do the same for any tenant. A package signed for one tenant is not accepted by another. The server-wide org is the operator's own key set: a key in it is trusted for every tenant. An operator that wants strict per-tenant trust sets no `--verification-org-id`; each tenant then trusts only its own keys.

It's optional because the threat models diverge:

- **Single-org deployments** where all package authors are trusted operators don't need it. The compiler has no process sandbox: a package's build code runs with the compiler's OS privileges (see [The compiler threat model](#the-compiler-threat-model)), so this holds only while every author is trusted.
- **Multi-org deployments** where tenants upload their own packages need it. Without signature verification, a tenant-write key (which can upload packages) becomes equivalent to a code-execution capability on the server host.

Reach for `--require-signatures` whenever the package author is not the server operator.

### Signing keys and the trust model

Package signing uses **Ed25519** asymmetric cryptography. Each key is a pair:

- **Private key** — used to sign packages. Kept secret. A publisher that signs
  with `cloacinactl` keeps it in a file on its own machine. A program on the
  library API can keep it in the database instead, encrypted at rest (the
  32-byte AES-256 *key encryption key* protects it).
- **Public key** — used to verify signatures. Distributed to verifiers.
- **Key fingerprint** — the SHA-256 hash of the public key, used to identify
  which key signed a package.

Keys are managed **per-organization**. On a server, the organization of a tenant is derived from the tenant's name, and the server-wide org is the UUID of `--verification-org-id`. The trust model has three roles:

- **Signing keys** — owned by an organization and used to sign its packages.
- **Trusted keys** — public keys an organization accepts signatures from during
  verification. A key must be trusted before packages signed with it will verify.
- **Trust ACLs** — a parent organization can be granted trust in a child
  organization, so it accepts everything the child trusts. This is how
  organizational trust hierarchies are expressed.

Verification proves the package was signed by a key the verifying organization
trusts; it does not inspect what the package does. See the next section.

### What it doesn't protect against

Signature verification proves *who* signed the package, not *what's in the package*. A signed malicious package still runs malicious code; signatures don't sandbox. The compiler does not sandbox either: it bounds the environment, the time and the resources of a build (see below). Use signatures together with a compiler per tenant.

## The compiler threat model

`cloacina-compiler` runs `cargo build` on packages submitted by — possibly untrusted — package authors. This is the most dangerous code path in the entire system: arbitrary Rust code is being compiled, which means arbitrary build scripts (`build.rs`) and arbitrary proc-macro code can run with the compiler's privileges. A package can also name a constructor provider crate (a Cargo dependency, or a `[metadata.providers]` entry with a registry, path or git source); the compiler builds that crate and runs its manifest binary.

There is no process sandbox around any of this. The compiler starts these child processes for a package: `cargo fetch`, the build, for provider bundling `cargo metadata`, the provider crate's build and its manifest binary, and the describe child that reads the built package's metadata (see [The describe step](#the-describe-step-reading-a-packages-metadata)). Every one of them gets:

- **A cleared environment.** The child inherits only `PATH`, `HOME`, `CARGO_HOME`, `RUSTUP_HOME`, `RUSTUP_TOOLCHAIN`, `TMPDIR`, `TERM` and `CARGO_PROFILE_DEV_DEBUG`, plus the build wiring the compiler sets by name (`CARGO_TARGET_DIR`, the `--vendor-dir` `CARGO_HOME`). The two steps that download and run no package code (`cargo fetch`, `cargo metadata`) also inherit the proxy, certificate and cargo network variables. `DATABASE_URL` and the rest of the compiler's environment are not passed.
- **The build timeout** (`--build-timeout-s`). Past it, the child and its process group are killed. A timed-out `cargo build` is marked `timed_out` and the stale-build sweeper reclaims the row; a timed-out fetch or provider step fails the build. The describe child has its own limit, `--describe-timeout-s` (120 seconds by default); past it the build fails.
- **`setrlimit` resource caps** (CPU, memory, file descriptors, processes). Linux only.

Network and dependency resolution depend on the cargo flags:

- **The binary's default flags are `build --release --lib --frozen --offline`.** Cargo resolves the package only against the cargo home the operator curated (`--vendor-dir`) and downloads nothing for it.
- **With `--frozen`/`--offline` dropped** (`--cargo-flags-replace`; the Helm chart's default is `build --lib`), the build has two phases: `cargo fetch` downloads the dependency graph from the network, then the build runs with `--offline` appended.
- **`--offline` binds cargo, not the code cargo runs.** A build script, a proc-macro or a provider's manifest binary can open any connection the host allows. Provider bundling does not use the cargo flags: its cargo steps can download.

### The describe step: reading a package's metadata

A package's metadata is in its code: its tasks with their dependencies, trigger rules, retry policy, time limit and placement, its triggers and cron schedules, its reactors, graphs and constructor nodes, and its declared params and secrets. A Rust library answers calls for it. A Python package registers it when it is imported. So reading the metadata runs the package's code: opening a library runs its load-time code, and an import runs the module.

The compiler process does not do this. After the build it starts a child, the compiler binary in describe mode. The child opens the built library, or imports the Python package, and writes one metadata document. The compiler stores the document with the build (`workflow_packages.metadata_document`).

- **What runs.** The package's load-time code, and for a Python package the top level of its entry module and of what that imports, its dependencies included. It runs in the child, as a build child: the cleared environment (no `DATABASE_URL`), the resource caps and the `--describe-timeout-s` limit.
- **What it can reach.** What build code can reach: the compiler's files and, on Linux through `/proc`, the compiler's command line and environment (see below). With a compiler per tenant that is one tenant's build credential.
- **When it fails.** A package that cannot be described, or whose describe passes the time limit, fails its build: the package gets `build_status` `failed` and the reason in `build_error`.
- **Packages built before the document existed.** The compiler describes each one from its stored build, with no new build and no upload, and the package stays in service. A package it cannot describe keeps `build_status` `success` and gets the reason in `describe_error`, which the workflow routes return.

A server reads this document and nothing else from the package (see [Tenant code and the server process](#tenant-code-and-the-server-process)). An agent opens the library, or imports the Python package, in its own process, to run the package's tasks.

### Python packages: what the compiler downloads

A Python package that is published with a `requirements.lock` and no `vendor/` folder gets its dependencies from the compiler. For each platform of its settings the compiler runs `uv pip install` on the lock file and stores the installed wheels as one set per platform. A package that ships `vendor/` is not touched: the compiler runs no `uv` and downloads nothing for it.

- **What runs.** `uv`, as a build child: the cleared environment, the timeout and the resource caps above, plus the proxy and certificate variables. It installs wheels only (`--only-binary :all:`), so no build script and no code of a dependency runs in the compiler: a wheel is unpacked, not executed. A dependency with no wheel fails the build.
- **What it downloads, and from where.** The wheels that the lock file names, and the index pages of those distributions, over HTTPS from the package index of the compiler's settings (`--python-index-url`; PyPI by default: `pypi.org` and `files.pythonhosted.org`). With `--python-wheel-dir` it also reads wheels from a folder of the compiler image. With `--python-offline` it opens no connection: the wheels come from that folder, or from a `uv` cache in the image, and a wheel that is not there fails the build by name.
- **What the package's author controls.** The names, the versions and the hashes in the lock file. Not the source: the compiler refuses a lock file that holds anything other than pinned versions with hashes (an option such as `-r` or `--index-url`, a URL, a path), and it runs `uv` with `--no-config`, so a `uv.toml` in the package does not choose the index. The hashes are the author's own: `--require-hashes` makes the compiler install the files the author locked, and does not make those files safe.
- **Where the files go.** Into the stored set of the package, and from there into `vendor/<platform>/` on the servers and agents that load the package. The dependencies then run with the package's tasks, with the same reach as the package's own code (see [What a task can reach on its agent](#what-a-task-can-reach-on-its-agent)). In the compiler, the describe child imports the package with the set of the compiler's own platform, so the dependencies the package imports at its top level run there too, with the reach of build code.
- **What this adds to the compiler's network needs.** Egress to the index, unless the compiler is offline. A compiler with restricted egress needs the index and its file host allowed, an index mirror inside the network, or an image that carries the wheels: see [Running the Compiler](../../../how-to/service/running-the-compiler/#python-packages-vendoring-dependencies).

The threat model the compiler addresses:

- **Resource exhaustion** by malicious or pathological builds — bounded by the timeout and the rlimits.
- **The compiler's environment variables** — not inherited by any child.
- **Dependency substitution** — bounded by `--frozen --offline` with a curated cargo home, when the operator keeps those flags.
- **A lock file that reads the compiler's files or another server** — refused before `uv` starts: a lock file holds pinned versions with hashes only.

The threat model the compiler does NOT address:

- **Network access from build code** — the compiler does not block it. Block it outside the compiler (a firewall or a NetworkPolicy on the compiler's egress).
- **The compiler's files** — build code has the compiler's user id. It can read and write the shared cargo target directory, the cargo home, the temp directories and other packages' sources and build outputs in them. On Linux it can read the compiler's command line and environment through `/proc`, so the compiler's database URL is in its reach: give the compiler a database role with the least rights (see [Running the Compiler](../../../how-to/service/running-the-compiler/)).
- **Other tenants' builds in the same compiler** — run one compiler per tenant (`--tenant-schema`) to separate them.
- **Kernel exploits** from malicious build scripts — no namespace isolation.
- **CPU-side-channel attacks** between concurrent builds on the same host — not currently in scope.
- **Operator-level account compromise** of the compiler service account — the operator is trusted; the package author is not.

### What a tenant's build can reach

Build code is a build script, a proc-macro, or a provider crate's build. It
runs as the compiler's user, inside the compiler's container. What it can
reach depends on which compiler builds the package.

**A tenant compiler that the server made** (Kubernetes or Docker actuator,
`fleet.compiler.enabled`; `public` gets one like every tenant; see
[Run cloacina-compiler in Production](../../../how-to/service/running-the-compiler/#how-many-compilers-a-deployment-runs)):

- **Other tenants' source and build output: no.** The compiler serves one
  schema and runs in its own pod in the tenant's namespace. Its home and temp
  directories are the pod's own `emptyDir`s, emptied each time the compiler
  starts. Its target directory, cargo home and `uv` cache are on the tenant's
  cache claim `cloacina-compiler-cache` (with `fleet.compiler.cacheClaim`, the
  default): the claim holds that one tenant's caches only (downloaded crates
  and wheels, and the build output of the tenant's packages), not the
  unpacked package sources and not the database or index URL, and is deleted
  with the tenant. The caches outlive a
  restart: build output that one package's build code wrote into the target
  directory stays there for the tenant's next builds, until the tenant is
  removed or the claim is deleted. Packages of one tenant share the target
  directory while the compiler runs, with or without the claim.
- **The database URL: yes.** The URL is the pod's `DATABASE_URL` environment
  variable, from a Secret. It is not on the command line. Build code has the
  compiler's uid, so it can read `/proc/<compiler pid>/environ`. The build role
  limits what the URL opens; it does not hide the URL. The same holds for a
  Python package index URL set with `fleet.compiler.python.indexUrl`: it is in
  the same Secret and in the compiler's environment.
- **What that URL opens: the tenant's build tables, nothing else.** The user
  is the tenant's build role, `<tenant>$build` (`public$build` for `public`).
  It has `SELECT, UPDATE` on `workflow_packages`, `SELECT` on
  `workflow_registry`, and `SELECT, INSERT, DELETE` on `package_providers` and
  `package_artifacts`, all in the tenant's own schema, and `USAGE` on that
  schema. It also has `SELECT` on `__diesel_schema_migrations` and
  `cloacina_schema_release` of that schema: the compiler's schema check at
  start reads which migrations are applied and which release wrote the schema.
  It has no right on another tenant's schema, no right on any table of
  `public` (keys, accounts, secrets, audit rows), no other table of its own
  schema, and cannot create a table anywhere. A table that the tenant schema
  lacks is found in `public` by name and Postgres refuses it: it is not read.
  `public$build` has the same six tables in `public` and nothing else there.
- **How long the URL works.** The server sets a new password each time it
  starts the compiler, and keeps no copy. A URL read by a build stops working
  at the compiler's next start (after its queue has been empty for the
  cooldown, 300 s by default). A compiler that never runs out of work keeps
  its password until it stops. The URL stops working at once when the tenant
  is deleted: the role is dropped.
- **The network.** The compiler pods' NetworkPolicy allows DNS, the database
  port and, by default, TCP 443 to public IPv4 addresses. The tenant's agent
  policy adds the server. No ingress is allowed. With
  `fleet.compiler.egress=none` a build reaches DNS, the database port, the
  server and the listed CIDR blocks only. The policy binds on a CNI that
  enforces NetworkPolicy.
- **The Kubernetes API: no token.** The pod mounts no service account token.
- **The node and the container's root filesystem.** The pod runs as uid
  `10001` with a read-only root filesystem, no capabilities and the
  `RuntimeDefault` seccomp profile.
- **The compiler process.** Build code has its uid: it can signal it, and it
  can leave a process behind that outlives the build until the pod stops.

**A compiler that the operator runs** (the chart's own compiler, which the
chart renders only with the fleet compilers off, or one run by hand): as above
for the process. Its URL is the one the operator gives it, and opens what
that role is granted; the chart gives it the server's URL, which reaches every
schema (the single-trust install). Its target directory, cargo home and temp
directories are shared by every package it builds, and the chart writes no
egress rule for it.

If package authors are not trusted, do not let them upload to a compiler that other tenants share, and do not give that compiler a database role that reaches other tenants. For closed-org deployments (single-team, vetted package authors), the limits above are the bound.

## Multi-tenant isolation

CLOACI-I-0106 closed the historical "isolation gaps" that existed in earlier server releases. The current state is **strong by default**:

- **Fail-closed `SET search_path`.** Per-tenant connection acquisition sets `search_path` strictly to the tenant's schema; a failed `SET search_path` is a hard error, not a silent fall-through to `public`. This closes the cross-tenant data-leak risk that existed pre-I-0106.
- **The tenant's server role on each tenant connection** (CLOACINA-T-1080). The server's pool of a tenant connects as the admin user and, at each checkout, runs `SET ROLE "<tenant>$server"` next to the `search_path`. The role is `NOLOGIN`, has no password, and holds `SELECT, INSERT, UPDATE, DELETE` on the tenant tables of its own schema (`SERVER_ROLE_TABLES`) and `USAGE` on that schema, nothing else. So Postgres refuses a query of the server's own code that leaves the tenant's tables: another tenant's schema, a table of `public`, a global table, or a table the tenant schema lacks, which the `search_path` would find in `public`. `public` is a tenant like the others: its pool takes `public$server` with the same table list, and the global runner runs on it. Each named tenant's pool holds 2 connections per replica, as before. No credential is issued, stored or rotated for the role; the admin user's credential is the only one. This guards against the server's own mistakes: code on the connection could `RESET ROLE`, and since CLOACINA-T-1075 the server runs no tenant code.
- **Each tenant connection names its role in `pg_stat_activity`** (CLOACINA-T-1170). `pg_stat_activity.usename` shows the admin user for every connection of the server. So the same checkout also sets `application_name` to the role it took, `<tenant>$server`, in the same statement batch as `SET ROLE`: when `SET ROLE` fails, Postgres keeps none of the batch, and the connection gets `application_name` `failed:<tenant>$server` (cut to 63 bytes) before the checkout is refused. A check outside the server counts the connections of each tenant by `application_name`, on every replica, idle ones included, and sees a pool that cannot take its role. The server sets `application_name` itself, as any client can: it tells what the server did, it is not proof of the role. What proves the rights is Postgres refusing a query: that `<tenant>$server` reaches its own schema only, and that another tenant's table is refused to it. The admin pool takes no session role and leaves `application_name` as the connection URL sets it.
- **The global tables are in their own schema, `cloacina_global`** (CLOACINA-T-1080): keys and their sessions, local accounts, tickets, the login throttle, OIDC login flows, audit rows, agent pools, limits, desired counts and scale state, fleet agents and their one-time public keys (`fleet_agent_keys`), the result inbox, signing and trusted keys, trust grants, reactor owner addresses, and the global outbox (work packets, deliveries, reactor events). The server reads them through its admin pool only (search path `cloacina_global, public`). No server role has a grant there. `public.delivery_outbox` holds `public`'s own run-finished notices. The server moves the tables there at its start; embedded use keeps every table in its own schema.
- **Reactive state per tenant** (CLOACINA-T-1080). The graph scheduler gives each reactor and accumulator its tenant's pool: their state, firings and recovery events are in the tenant's schema, where the tenant's runner reads the firings. Two tenants with a graph of the same name keep separate state.
- **Per-tenant `DefaultRunner` instances** held in `TenantRunnerCache`, one for every tenant from server start until the tenant is deleted. Workflow execution lands in the tenant's schema, not in a shared global runner.
- **Per-tenant trigger filtering.** `GET /v1/tenants/{id}/triggers` routes through a tenant-scoped `Database`; the underlying SQL hits the tenant's schedules table, not a shared global table.
- **Teardown orchestration** on `DELETE /v1/tenants/{name}` (CLOACI-T-0581, CLOACINA-T-1095): revoke keys and send the revocation notice → evict runner cache → evict DB cache → remove the compiler, the agents and their rows under the fleet lock → delete the tenant's admin-schema rows and drop schema and user in one transaction. A tenant made again with the same name gets no account, key, trusted key, pool or agent of the removed one; the audit rows stay, and the new tenant's own audit reads begin after the `tenant.removed` row. Cache eviction is part of the teardown; the historical "restart the server to reclaim the cache" workaround is gone.

- **Computation graphs carry their tenant.** The server stamps every graph, reactor and accumulator with the tenant of the runner that loads it: `public` for the packages of the `public` tenant, the tenant's name for the others. The server refuses to load a graph with no tenant. A key sees, injects into, fires and pauses the graphs of its own tenant only; a key of another tenant cannot reach the graphs of `public`. Reactor ownership and the owner-address table use the same `(tenant, name)` pair. Graphs with no tenant, open to every caller, exist in embedded use only (a `ComputationGraphScheduler` in your own process, no server, no tenants).

What multi-tenant isolation **does not** guarantee:

- **CPU side-channels** between tenants' code on one host. Each tenant's tasks run in its own agents, but agents of several tenants can run on one node; with single trust every tenant's code runs in the one server process. An attacker who can run code in one tenant can in principle observe timing of code in another on the same host. If this threat is in scope, keep each tenant's agents on their own nodes.
- **Privileged operator actions.** An `is_admin` key can do anything; key compromise = total compromise. Treat `is_admin` keys like AWS root credentials.
- **Postgres-level row-level security.** Cloacina relies on schema-level isolation and the `SET search_path` enforcement above; it does not layer Postgres RLS policies on top. If your compliance posture requires defense-in-depth at the DB layer, layer RLS yourself.
- **Tenant isolation of the agents on the Docker actuator.** The Docker actuator (`CLOACINA_FLEET_ACTUATOR=docker`) is for one user: a laptop, a single machine, development. Every tenant's agent and compiler containers run on one Docker host and join one network, with no namespaces, no network policies and no hardened pods, so nothing at the host or network level keeps one tenant's containers from another's. Run several teams on one server with the Kubernetes actuator only: a namespace per tenant, a per-tenant `NetworkPolicy` and hardened pods. The server logs a warning at start when the actuator is `docker` and more than one tenant exists.

### Ownership on the fleet and the delivery socket

The authorization table decides the level a route needs. Which agent, which dispatch and which outbox row a key may touch is decided by ownership, in one module (`cloacina::security::ownership`) that the agent routes, the fleet result path and the delivery WebSocket all call.

- **An agent has an owner.** The owner is the tenant and the API key that registered the agent. Only that key may register the same agent id again, send its heartbeat, report a result for it, top up its one-time keys, or open its `agent:<id>` delivery socket. A register for an agent id that another tenant or another key holds is refused with `409 agent_id_taken`. A call for an agent id that is not registered is refused with `404 agent_not_registered`, and a call for another key's agent with `403 agent_access_denied`. A platform admin key gets no bypass.
- **Agents that share one key are one owner.** The Kubernetes actuator gives every agent of a tenant the same key, so those agents can act as each other. Agents that must be separate need separate keys.
- **A result counts only from the agent the work went to.** The server accepts a task result only from a registered agent, in the tenant of the dispatch, that is the agent the work packet is addressed to, and only with the `dispatch_id` of that packet. When an agent is evicted and its packet is re-targeted, the packet is addressed to the new agent and its result is the one accepted. A graph firing has no `dispatch_id`; the tenant and agent check is the same. A report stored for another server replica carries the tenant and the agent of its sender, and the replica that takes it runs the same check.
- **A delivery connection has a recipient and a tenant.** Who may open which recipient is in the [WebSocket protocol reference](../../../reference/websocket-protocol/#recipients-who-may-subscribe). An `ack` applies only to an outbox row addressed to the connection's own recipient and tenant.
- **Agent rows from before the owner existed.** A row that an older server wrote has no owner. A key of the row's tenant may heartbeat, report and top up for it, as before; nobody may open its `agent:<id>` socket. The next register for that id by a key of the row's tenant makes that key the owner. An agent registers at the start of every session, before it opens the socket, so the row gets its owner at the agent's first reconnect after the upgrade.

### What a task can reach on its agent

A task runs on a `cloacina-agent` of its own tenant, in a worker process of the agent: a Rust task as a loaded library, a Python task in an interpreter of the worker. The worker has the agent's user, files, network and environment, and its own memory. A worker can be warm: after a task it runs the next tasks of the same package version and tenant, with the package still loaded, one at a time, and never a task of another tenant, package or version (see [warm workers](../execution-agent-fleet/#warm-workers)). Tasks of one warm worker share the package's process state: module-level state, statics, the memory of the process. A task marked `inline` runs inside the agent process and shares the agent's memory. A worker process is a boundary for memory use and for crashes (see [worker processes and limits](../execution-agent-fleet/#worker-processes-and-limits)); it is not a security boundary between the tasks of one agent.

- **The Kubernetes API.** Agent pods mount no service account token (`automountServiceAccountToken: false`, in the actuator's Deployment and in the `cloacina-agent` chart), and the per-tenant `NetworkPolicy` allows egress only to DNS and the server.
- **Other tenants' containers, on Docker.** The Docker actuator puts every tenant's containers on one network with no policy, so a task's network reach is not limited to DNS and the server. The Docker actuator is for one user only (see [Multi-tenant isolation](#multi-tenant-isolation)).
- **The agent's API key, by the ordinary routes.** The agent reads the key at start, overwrites the value in its start-time environment and removes `CLOACINA_API_KEY`. `std::env`, Python's `os.environ` and `/proc/self/environ` do not hold the key. The agent keeps no key in a file, and sets no default header on its HTTP client.
- **The agent's API key, in memory.** The agent holds the key in its own memory for its calls to the server. A worker process is started with no key: the agent fetches the package and reports the result itself. An inline task shares the agent's memory, so native code in it, or a read of `/proc/self/mem`, can find the key. A task in a worker has the agent's user id, so it can read the agent's memory where the kernel lets one process of a user read another's (`ptrace`, `/proc/<pid>/mem`). A key given with `--api-key` is in the agent's argument list, and a key file (`--api-key-file`) is readable by the agent's user: both are readable by a task.
- **What that key opens.** A managed agent's key is scoped to its tenant with the role `agent`. On Kubernetes every agent of the tenant has the same key; on Docker each container has its own. The key can call the agent routes (register, heartbeat, top up one-time keys, report a result, and fetch the tenant's artifacts, source and providers by digest), get a WebSocket ticket, and open an `agent:<id>` delivery stream of its tenant. Every other route answers `403`: it cannot read the tenant's workflows, package source, executions, events, triggers, fleet view or limit, cannot reach the computation-graph routes, cannot fire a reactor or inject into an accumulator, cannot publish or execute, cannot read or manage secrets, keys or accounts, and cannot reach another tenant.
- **Secrets.** A task receives the secrets its package declares, through the run's `$secret` bindings, unwrapped by the agent for that one execution. The server sends no other secret: a dispatch whose context names a secret the package does not declare is refused, with an audit row (`secret.refused`), and the agent refuses any name the work packet does not carry. The bindings are the caller's: a task cannot change them for a later task. A package with no declaration (no metadata document, or one built before `secrets(...)`) receives no secret. The secrets of a dispatch are wrapped to one of the agent's one-time public keys and never sent in plain text. The public keys are in `cloacina_global.fleet_agent_keys`, one pool per agent that every server replica shares; a dispatch takes a key with one delete of its row, so no key is used twice, also across replicas. A task whose agent has no key left waits (`secret_keys`) and is not sent without its secrets. The private keys stay in the agent's memory. The agent hands the secrets to the task's worker process over a pipe: they are not in the worker's arguments or environment, and the agent does not log them. A worker holds the secrets of the task it runs. In a warm worker the next task gets only its own secrets: the worker overwrites the line that carried a task's secrets once it has read it, and drops the task's secrets when the task ends. The memory they were in is not overwritten, and the next task is code of the same package and tenant: package code that keeps a secret in a global keeps it for the next task of the worker. Inline tasks of one tenant that run on the same agent share its memory, so a task can find another running inline task's unwrapped secrets there.
- **The files of other tasks.** Each worker has a temporary directory of its own, which the agent empties after each task and removes when the worker ends. Every worker of an agent runs as the same user, so a task can read the files of another task that runs at the same time, and the agent's package cache.

### What a stored secret is bound to

One key-encryption key (`CLOACINA_SECRET_KEK`) wraps each tenant's data key, and the data key encrypts the tenant's secrets (AES-256-GCM). Each ciphertext carries associated data: the wrapped data key is bound to its tenant (`cloacina:dek:v1:<org_id>`), and a secret's value to its tenant and its name (`cloacina:secret:v1:<org_id>:<name>`). A person with write access to the database who copies a data key or a secret row into another tenant's schema, or to another secret name, gets a row that does not decrypt. The binding does not stop that person from deleting rows, or from putting back a row of the same tenant and name from a backup. Signing keys and the OIDC refresh column are wrapped under the same key-encryption key with no associated data.

For the operational mechanics — how to provision tenants, how to safely decommission them, how to rotate per-tenant credentials — see the [Multi-tenancy explanation](../multi-tenancy/) and the multi-tenant how-tos under `/service/how-to/`.

## Traffic in transit and the network

**The server ends no TLS.** `cloacina-server` listens on plain HTTP. TLS ends in the cluster, in a service mesh with mTLS or in a gateway in front of the server; the operator provides it (CLOACINA-T-1069). Without one, every bearer key, task context and package crosses the cluster network in clear text:

- **Encrypted with an ingress or gateway:** clients outside the cluster to the ingress; agents that reach the server by an `https://` URL.
- **Encrypted only with a mesh:** the reactor inject that one server replica forwards to another, sent to a pod IP.
- **Encrypted as the URL sets:** the server and compiler connections to Postgres. The chart's bundled Postgres is not set up for TLS.
- **Encrypted by the server's TLS client:** its calls to the identity provider, the Kubernetes API and an `https://` alert webhook.

The agent trusts the system roots of its image, and a private CA given with `--ca-file` (`CLOACINA_AGENT_CA_FILE`). See [Transport Security](../../../how-to/service/transport-security/) for what a mesh or a gateway must do.

**Who can reach which port.** The Helm chart closes its ports with NetworkPolicies by default: the API port is open to the server pods, the agents the server makes and `server.networkPolicy.from`; the metrics port to `metrics.networkPolicy.from`; the chart compiler's port to `compiler.networkPolicy.from` (nobody by default); bundled Postgres to the server and the compilers. A tenant's agents reach only DNS and the server's API port; its compiler, DNS, the database, the server and its build egress. The policies are a second line behind authentication: every API route still checks its key. They take effect only on a CNI that enforces NetworkPolicy, and they do not limit the server's own egress.

**The agent policy is checked at start.** With the Kubernetes actuator and `fleet.networkPolicy.enabled`, a server that cannot write the tenant NetworkPolicy (the server endpoint variables unset, or no RBAC for `create`, `patch` and `delete` on `networkpolicies`) does not start. It does not run agents without their policy.

**Bundled Postgres has a generated password.** An empty `postgresql.auth.password` makes the chart generate one and keep it in a Secret; the server and compiler manifests read it from the Secret and do not hold it.

## `/metrics` and `/health` posture

The Prometheus `/metrics` endpoint and the `/health` + `/ready` probes are **unauthenticated**, per ADR-0005. This is a deliberate trade-off:

- **In favor:** no credential management on the scraping path; standard Prometheus deployment shape works out of the box; health probes work with off-the-shelf Kubernetes / load-balancer tooling.
- **Against:** metric values are observable side channels. From `cloacina_workflows_total{status="completed"}` an outside observer can infer whether a tenant is active and roughly how much work it's doing. Similar for `cloacina_active_tasks`.

When the server binary is started with no `--metrics-bind`, `/metrics` is on the API port. Every client that can reach the API can read it, and that includes each tenant's execution agents. Metric labels hold tenant names, workflow names and other names that tenants choose (graphs, reactors, accumulators, sources), so one tenant's code can read another tenant's names.

Deployments where this is unacceptable should start the server with `--metrics-bind <ADDR>` (env `CLOACINA_METRICS_BIND`). `/metrics` is then served only on that address, the metrics listener serves nothing else, and the API port answers 404 for `/metrics`. Limit who can reach the metrics address at the network layer. The Helm chart does both by default: `metrics.enabled` and `metrics.networkPolicy.enabled` are `true`, so a chart install has the metrics port, a ClusterIP Service for it, and a NetworkPolicy that admits to it only the peers listed in `metrics.networkPolicy.from` (nobody until you list your Prometheus). The NetworkPolicy takes effect only on a CNI that enforces NetworkPolicy. The scrape itself stays unauthenticated. `cloacina-compiler` has the same flag (`--metrics-bind`, env `CLOACINA_COMPILER_METRICS_BIND`).

`/ready` gives a fixed `reason` (`database unreachable`, or `python runtime unavailable; restart required`). The package that wedged the Python runtime is named in the server log only.

## See also

- [Manage API Keys](../../../how-to/service/manage-api-keys/) — create / list / revoke tenant + global keys.
- [Configure Local Accounts](../../../how-to/service/configure-local-accounts/) — self-managed username/password login with no IdP.
- [Configure OIDC Single Sign-On](../../../how-to/service/configure-oidc-sso/) — wire an issuer, the identity→tenant allowlist, and multi-tenant memberships.
- [Multi-tenancy](../multi-tenancy/) — operational mechanics of tenant isolation.
- [Package Format](../../engine/package-format/) — how `.cloacina` archives are structured.
- [Packaged Workflow Architecture](../../engine/packaged-workflow-architecture/) — the FFI / cdylib trust boundary.
- [Require Signed Packages](../../../how-to/service/require-signed-packages/) — the operator-side mechanics of turning on signature enforcement: `--require-signatures`, the trusted keys of each tenant and the optional `--verification-org-id` setup, audit-log expectations, and recovery if you lock yourself out.
- [Package Signing](../../../how-to/service/security/package-signing/) — how to set up the signing pipeline.
- [Running the Compiler](../../../how-to/service/running-the-compiler/) — compiler threat model + Phase 1 hardening flags.
- **CLOACI-A-0005** — Deployment-mode trust model (the authoritative ADR for this page).
- **CLOACI-I-0103** — Signature verification at the canonical load path.
- **CLOACI-I-0104** — Compiler hardening Phase 1.
- **CLOACI-I-0106** — Multi-tenant abstraction (fail-closed search_path, 4-step teardown).
