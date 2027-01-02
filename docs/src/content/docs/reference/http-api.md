---
title: "HTTP API Reference"
description: "The rules of the Cloacina server REST API that apply to many routes"
sidebar:
  order: 6
---

The server (`cloacina-server`, started with `cloacinactl server start`) has a
REST API. The [HTTP API specification](../http-api-spec/) gives each route
with its parameters, its request and response bodies, and the error codes of
each status. The server generates it. This page gives the rules that apply to
many routes, and the behaviour that a schema cannot show.

Each route that needs a key is under the `/v1/` prefix. The probes `/health`,
`/ready` and `/metrics`, and `/openapi.json`, are at the root and need no key.
The old name of the server command is `cloacinactl serve`.

## Route families

The specification has one page for each route family. The pages are
[health](../http-api-spec/operations/tags/health/), [auth](../http-api-spec/operations/tags/auth/), [keys](../http-api-spec/operations/tags/keys/), [tenants](../http-api-spec/operations/tags/tenants/), [secrets](../http-api-spec/operations/tags/secrets/), [trusted-keys](../http-api-spec/operations/tags/trusted-keys/), [workflows](../http-api-spec/operations/tags/workflows/), [instances](../http-api-spec/operations/tags/instances/), [backfills](../http-api-spec/operations/tags/backfills/), [executions](../http-api-spec/operations/tags/executions/), [triggers](../http-api-spec/operations/tags/triggers/), [graphs](../http-api-spec/operations/tags/graphs/), [websockets](../http-api-spec/operations/tags/websockets/), [fleet](../http-api-spec/operations/tags/fleet/), [agents](../http-api-spec/operations/tags/agents/), [compiler](../http-api-spec/operations/tags/compiler/), [audit](../http-api-spec/operations/tags/audit/). The
permission of each route is in [Authorization: Routes and Roles](../authorization/).

## Rules for each response

### Error envelope (`ApiError`)

An error response of a route handler has this JSON body:

```json
{
  "error": "human-readable message",
  "code": "machine_readable_code"
}
```

The body always has the two fields. [API Error Envelope](../api-error-envelope/)
lists each code by route and status, and gives retry advice. Most routes that
read a JSON body send the plain-text rejection of the web framework for a body
that they cannot read. That page tells which routes do not.

A `500` body never holds the text of a database error or of another internal
error. It holds a fixed message and the code `internal_error`. The server logs
the cause at error level with the `request_id` of the response.

### Request correlation: `x-request-id`

The outermost middleware adds an `x-request-id` header to each response. The
server log has the same ID in the `request_id` field. Keep this header of each
non-2xx response. Only this ID connects a failure on the client to the server
log. The server makes a new UUID for each request. It does not read an
`x-request-id` header that the client sends.

### Server release: `x-cloacina-version`

Each response has the header `x-cloacina-version` with the release of the
server (for example `0.12.0`). `cloacinactl` reads it from its first answer.
If its own minor version is different, it prints one warning on stderr, and
the call continues. The server refuses no client because of its version. The
Rust client gives the value as `Client::server_version()`. It sends
`user-agent: cloacina-client/<version>` (`cloacinactl/<version>` from
`cloacinactl`).

### Lists and open values

- A list response has the `{items, total}` envelope. A tenant route adds
  `tenant_id`. `total` is the number of items in the page, not the number of
  rows in the table.
- A status, a build state or a code is a string, and a later release can add a
  value. A client shows a value that it does not know as it is.
- The pool routes refuse an unknown request field. Their answers do not. A
  client ignores a field that it does not know in an answer of a newer server.
- A path that matches no route gets a JSON `404` with the code `not_found`.
  When the server includes the embedded web UI, a path outside the API
  prefixes gets the UI instead.

### Live execution events

The server streams live execution events through the WebSocket delivery
endpoint for `exec_events:<execution_id>`, not through server-sent events. The
events route of an execution gives the events up to now. See
[WebSocket Protocol](../websocket-protocol/).

## Authentication

Each route except the public routes needs an API key as a Bearer token
(`Authorization: Bearer clk_...`). A key has the prefix `clk_` and then a
cryptographically random string. The authorization middleware of the `/v1`
routes does these steps:

1. It reads the `Authorization: Bearer <key>` header.
2. It hashes the key with SHA-256.
3. It looks in the least-recently-used (LRU) key cache (256 entries, 30-second time to live).
4. If the cache does not have the key, it looks in the database.
5. It checks the permission of the route for the role of the key, and the tenant of the path.
6. If the checks pass, it gives the key to the handler.

The roles are `admin`, `write`, `read` and `agent`.

- A key of a tenant gets `403 tenant_access_denied` on a route of another tenant.
- A key whose role does not hold the permission gets `403 insufficient_permissions`.
- A platform route gets `403 admin_required` for a key that is not a platform
  admin key (`is_admin = true`).
- A missing or malformed header, or an unknown or revoked key, gets `401`. A
  key after its `expires_at` gets `401 key_expired`.

## Public endpoints

- The `/ready` reason `python runtime unavailable; restart required` means
  that a package import hung and blocked the embedded Python interpreter. Only
  a restart of this process makes it usable again. The `PYTHON RUNTIME
  WEDGED` error line of the server log names the package.
- `cloacina-server emit-openapi` prints the specification to stdout, with no
  database. The repository has a copy at `docs/public/openapi.json`.
  `angreal docs spec-check` fails when the copy and the server are different.

The specification has each mounted route, also the probes, the agent protocol
and the WebSocket upgrades. The frames of a WebSocket connection are in
[WebSocket Protocol](../websocket-protocol/).

## Login, keys and tenants

- The request field is `role`. The response field is `permissions`. They hold
  the same value. The two names stay for backward compatibility.
- A key from `POST /v1/auth/keys` without `platform_admin` belongs to the
  tenant `public`. A tenant admin cannot revoke a key of another tenant.
- A new `max_priority` applies to the next request of the key on each server.
  It also applies to the next run of each package and schedule that the key
  set a priority for.
- The `tenant_id` of a URL path is the `name` that `POST /v1/tenants` created.
  A tenant response never holds the database password. If you need it, send
  your own `password`.
- See [Configure OIDC / SSO login](../../how-to/service/configure-oidc-sso/)
  for the login routes.

### DELETE /v1/tenants/{schema_name}

The server does the teardown steps in this order. Each step writes a
structured audit event with its duration.

1. **Revoke the API keys** of the tenant and delete its WebSocket tickets.
   New requests to the tenant then fail. Each server clears its key cache
   when the revocation notice arrives.
2. **Evict the `DefaultRunner` of the tenant** from `TenantRunnerCache`. The
   server waits for a graceful drain, at most `--tenant-deletion-drain-timeout-s`
   (default 30 s). After that time, the server removes the runner from the
   cache and continues. A task that ignored the cooperative cancellation then
   fails at its next database write, after step 5 drops the schema.
3. **Evict the `Database` of the tenant** from `TenantDatabaseCache`. This
   releases the connection pool of the tenant.
4. **Remove the compiler and the agents of the tenant.** The server deletes
   its limit, desired count, pools and agent rows. It holds the fleet lock for
   this step, and waits at most 30 s for the lock.
5. **Delete the rows of the tenant in the admin schema, and drop the schema
   and the user** with `DatabaseAdmin::remove_tenant` (CASCADE), in one
   transaction. Each lock wait is at most 5 s. The audit rows stay. See
   [Decommission a tenant](../../how-to/service/decommission-a-tenant/#what-the-delete-removes-and-what-stays).

If a step fails, the server stops. The earlier steps stay done. Each step is
idempotent, so a retry continues from the failed step. In the `200` body,
`runner_evicted` and `db_cache_evicted` are `false` when the cache had no
entry for the tenant. The teardown is still successful.

### Tenant settings

`GET /v1/tenants/{tenant_id}/settings` gives the settings of a tenant.
`PATCH /v1/tenants/{tenant_id}/settings` sets each setting that the body
gives; a setting that the body does not give keeps its value. A field that is
not a setting gets `400 invalid_request`.

Both routes need the permission `settings.manage`: the `admin` role of the
tenant, or a platform admin. A change writes the audit row `settings.set`.
The tenant removal deletes the settings. `cloacinactl tenant settings get|set`
uses the same routes.

| Setting | Default | Effect |
|---|---|---|
| `refuse_dirty_packages` | `false` | The upload refuses a package whose `[metadata] source` has `dirty = true`, with `400 dirty_package`. |

### The priority limit of a tenant

Each tenant has one limit: the best [priority](../../explanation/priority/)
that its work can have, 0 to 10. 0 is the best priority, so 0 is no limit. A
tenant with no setting has 0.

| Route | Effect | Permission |
|---|---|---|
| `GET /v1/tenants/{tenant_id}/limits/priority` | Gives the limit. | `limits.read`: each role of the tenant |
| `PUT /v1/tenants/{tenant_id}/limits/priority` | Sets the limit. | `limits.manage`: a platform admin |
| `DELETE /v1/tenants/{tenant_id}/limits/priority` | Removes the limit. | `limits.manage`: a platform admin |

The body of the `PUT` is `{"max_priority": 4}`. A number that is not 0 to 10
gets `400 invalid_priority`. Each route gives
`{"tenant_id": "acme", "max_priority": 4}`. The change applies to the next
execution that starts. It writes the audit row `priority_limit.set` or
`priority_limit.clear`. `cloacinactl tenant priority-limit get|set|clear` uses
the same routes.

### The tenants file

With `--tenants-file` ([server flags](../server-flags/)), the server reads a
[tenants file](../tenants-file/) at start and every `--tenants-file-poll-s` seconds (default 30).
It compares the SHA-256 digest of the content, so it sees a Kubernetes
ConfigMap update. A new digest starts a check of the whole file:

- A file that is not valid applies nothing. The last applied file stays in
  force, and the status gives the errors. A file that the server cannot read
  at start stops the start.
- One replica applies the file, under the Postgres advisory lock `15150708`.
- The server makes a tenant of the file that does not exist, as
  `POST /v1/tenants` makes it. It adopts a tenant that exists and that no
  file declares: the values of the file replace the stored ones.
- The server writes `max_agents`, `refuse_dirty_packages`, `max_priority` and
  each pool as the limit, settings and pool routes write them. Absent
  `max_agents` clears the agent limit; absent `refuse_dirty_packages` is
  `false`; absent `max_priority` clears the priority limit. The server does not
  write a value that is the same.
- A pool of a declared tenant that the file does not list stays, and is
  `undeclared`. A tenant or a pool that the file no longer lists is
  `undeclared`. The server removes no tenant, pool or agent: use the delete
  routes for that.
- When the apply of one tenant fails, the other tenants apply. The status
  gives the error, and the next read tries the tenant again.
- The server writes the `workflow_secrets` of each tenant of the file, by
  name: the Kubernetes Secret and the packages, never a value. An entry that
  the file no longer lists goes, and its packages lose it at once. The
  server skips an entry whose name a stored secret of the tenant has: the
  status gives the error, and the other entries apply. A tenant that the file no
  longer lists keeps its workflow secrets. See
  [Use secrets](../../how-to/workflows/use-secrets/#workflow-secrets-of-the-tenants-file).
- The server does not write the `members` to the database. Each replica
  puts them into its own OIDC allowlist, after each new file. See
  [Members from the tenants file](../../how-to/service/configure-oidc-sso/#members-from-the-tenants-file).

The file owns what it declares. The API refuses each write to it with
`409 declared_in_tenants_file`, also for a platform admin key. The message
names the tenant or the pool, and the path of the file:

| Route | Refused when |
|---|---|
| `POST /v1/tenants` | the file declares the name |
| `DELETE /v1/tenants/{schema_name}` | the file declares the tenant |
| `POST`, `DELETE /v1/tenants/{tenant_id}/limits` | the file declares the tenant |
| `PUT`, `DELETE /v1/tenants/{tenant_id}/limits/priority` | the file declares the tenant |
| `PATCH /v1/tenants/{tenant_id}/settings` | the file declares the tenant |
| `PUT /v1/tenants/{tenant_id}/pools/{pool}` | the file declares the pool, or the file declares the tenant and the pool is new |
| `DELETE /v1/tenants/{tenant_id}/pools/{pool}` | the file declares the pool |
| `POST`, `PUT`, `DELETE /v1/tenants/{tenant_id}/secrets...` | the file declares the name as a workflow secret of the tenant |

- A tenant or a pool that no file declares is API-managed. This includes an
  `undeclared` one: a pool that an adopted tenant had before, or a tenant
  that the file no longer lists. To delete a declared tenant, take it out of
  the file, wait for the apply, then delete it.
- The guard reads what the server applied, not the file on disk. For a name
  in a file that the server has not applied yet, `POST /v1/tenants` makes the
  tenant, and the next apply adopts it.
- For a workflow secret that the file no longer declares, `PUT` and
  `DELETE` find no stored secret, and `POST .../secrets` refuses its name
  with `workflow_secret_exists`.
- Keys, accounts, OIDC, trusted keys, package sources, other secrets,
  `fleet/provision`, `fleet/deprovision`, workflows and runs stay writable.

`GET /v1/tenants` and the pool routes give `managed_by` for each tenant and
pool: `file` or `api`. A tenant that the file no longer lists also has
`undeclared_at`.

Each created, adopted, changed or undeclared tenant gets an audit row of the
actor `server` (`tenant.create`, `tenant.adopt`, `tenant.update`,
`tenant.undeclare`). A row names the fields that changed, never a value.

`GET /v1/tenants-file` (platform admin) gives the state of the file:

- `configured`, `path` and `poll_seconds` of the server that answers;
- `last_read_digest`: the digest at the last read of that server;
- `applied_digest` and `applied_at`: the last applied file;
- `outcome`: `applied`, `refused`, `failed` or `none`, and `errors`;
- `declarations`: each declared and undeclared tenant and pool.

`cloacinactl tenants-file status` prints it.

### Package sources

The package sources of a tenant are the private git hosts, cargo registries
and Python index that the builds of the tenant fetch from.

- `GET /v1/tenants/{tenant_id}/package-sources` lists them, by name.
- `PUT /v1/tenants/{tenant_id}/package-sources/{name}` sets the source
  `name`, or replaces each of its fields. The audit row is
  `package_source.set`.
- `DELETE /v1/tenants/{tenant_id}/package-sources/{name}` removes it, or
  gives `404 package_source_not_found`. The audit row is
  `package_source.delete`.

The routes need the permission `settings.manage`, as the settings do. The
tenant removal deletes the sources. `cloacinactl tenant package-source
list|set|remove` uses the same routes.

| `kind` | Fields it needs | Optional fields |
|---|---|---|
| `git_https` | `host` (a `:port` can follow), `token` | `username` (default `x-access-token`) |
| `git_ssh` | `host`, `private_key`, `known_hosts` | — |
| `cargo_registry` | `url` (the index: `sparse+https://`, `https://` or `ssh://`) | `token` |
| `python_index` | `url` (`https://` or `http://`) | `username`, `password` |

- The name is 1 to 63 ASCII letters, digits, `-` and `_`. For a
  `cargo_registry`, it is the registry name that `Cargo.toml` uses.
- A field that the kind does not use gets `400 invalid_package_source`. A
  URL that holds a user name or a password gets it too.
- A tenant has one `python_index` at most, and one source of each git kind
  per host. A second one gets `409 package_source_conflict`.
- The server encrypts the `token`, `password` and `private_key` with its
  secrets key (`CLOACINA_SECRET_KEK`). With no key, a source with a
  credential gets `503 secrets_not_configured`. A source with a URL alone
  needs no key.
- No answer, log or audit row holds a credential. An answer gives
  `has_credential`.
- On Kubernetes, the server writes the sources of the tenant into the Secret
  `cloacina-package-sources` of the tenant namespace before each build. An
  operator can put the Secret `cloacina-package-sources-operator` in the
  namespace, in the same shape. The build reads it in place of the server's.
- The Python index URL of the server (`CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL`)
  is the index of the tenant `public` when `public` sets none. No other
  tenant gets it.

## Secrets, trusted keys and audit

- Each secret route returns `503 secrets_not_configured` when the server has
  no valid `CLOACINA_SECRET_KEK`. The reads give names, field names and times,
  never a value. See [Manage Secrets](../../how-to/service/manage-secrets/).
- `GET /v1/tenants/{tenant_id}/secrets` also lists each workflow secret of the
  tenants file, with `kind: "kubernetes"`, `k8s_secret` and `packages`, and
  no field names. A stored secret has `kind: "stored"`. With workflow
  secrets, the list needs no `CLOACINA_SECRET_KEK`.
- `POST /v1/tenants/{tenant_id}/secrets` refuses the name of a workflow
  secret with `409 workflow_secret_exists`. No route writes a workflow
  secret: the tenants file declares it.

### Trusted Keys

A trusted key is an Ed25519 public key that a tenant trusts for
[package signing](../../how-to/service/security/package-signing/). A revoked
key stays in the list. You cannot add it again. After a revoke, no upload with
this signer passes, unless the verification org also trusts the same key. The
id of a key of another tenant gets `404 trusted_key_not_found`. See
[Signature verification](#signature-verification).

### Audit

The server writes one audit row for each management action after it succeeds,
and one row for each authorization refusal of such an action.
[Read the Audit Record](../../how-to/service/security/audit-record/) lists the
actions and the fields.

## Workflow packages

### POST /v1/tenants/{tenant_id}/workflows

The upload is multipart. The server reads the `file` and `signature` fields by
name, in either order. The `signature` field is at most 16 KiB. It holds the
JSON text of the `.sig` file that `cloacinactl package pack --sign` writes:

```json
{
  "version": 1,
  "algorithm": "ed25519",
  "package_hash": "<SHA-256 of the archive, 64 hexadecimal characters>",
  "key_fingerprint": "<SHA-256 of the signer's public key, 64 hexadecimal characters>",
  "signature": "<the 64-byte Ed25519 signature of the hash, base64>",
  "signed_at": "2026-11-27T12:00:00Z"
}
```

The signer signs the 32 bytes of the SHA-256 of the archive. The signature
does not cover `signed_at`, and the server does not keep it.

The new version is a **candidate**: it waits for its build. The version in
service stays active and loaded until the build of the new version succeeds.
Then the server swaps the two in one transaction. If the build fails, the old
version stays in service. An upload of the same bytes returns the same
`package_id`. You can upload a version number one time for each package.

Each server replica loads a version in service at its next reconcile pass.
A request can need a workflow, graph, reactor or accumulator that its replica
has not loaded yet. Then that replica loads it at once from the stored metadata
document. A run that a client asks for right after the build starts on any
replica.

### A package with no version in service

`GET /v1/tenants/{tenant_id}/workflows` lists the packages in service. A
server can run a workflow when the `load_status` of its row is `loaded` (see
[Load status](#load-status)). With `?include_unbuilt=true`, the
list also has each package with no version in service: its first version is
`pending`, `building` or `failed`. Each row has `build_status`, which is
`success` for a package in service.

`GET /v1/tenants/{tenant_id}/workflows/{name}` gives the version in service of
the package `name`. For a package with no version in service, it gives the
first version, with its `build_status`. The `/source` route does the same.

### Package versions

A package keeps each version that a client uploaded. Each row has a build
state and a `superseded` flag:

| `superseded` | `build_status` | State | Meaning |
|---|---|---|---|
| `false` | `success` | active | In service. At most one per package. |
| `false` | `pending`, `building` | candidate | Waits for its build. The active version is not touched. |
| `false` | `failed` | failed | The build failed. The active version is not touched. |
| `true` | `success` | superseded | Was active. Can be made active again. |
| `true` | `skipped` | skipped | A newer upload or an activation replaced it before it was built, or while it was building. It is never built or made active again. `build_error` names the version that replaced it. |
| `true` | other | abandoned | A candidate that a newer upload or an activation replaced, after its build failed. |

A row of the versions list has `warnings` when the build found something that
it did not refuse. An example is a computation graph of a Python package that
does not run.

#### Load status

A build and a load are two steps. After the build, each server that runs the
tenant loads the version for itself. `load_status` tells what the last load
gave. The workflow list, the workflow detail and the versions list have it:

| `load_status` | Meaning |
|---|---|
| `waiting` | The version is in service and built. No server has loaded it yet. |
| `loaded` | The last load passed. |
| `failed` | The last load failed. `load_error` has the reason. |

A version that is not in service has `failed` or no `load_status`. `failed`
there is a version that the server tried and went back from. A row with no
build has no `load_status`.

With more than one server, the status is that of the last try of any server. A
server that fails writes `failed`, also when another server has the version
loaded and runs it. It tries again and writes `loaded` when the load passes.
For the times, see
[The next try of a failed load](../../explanation/service/reconciler-pipeline/#the-next-try-of-a-failed-load).

An older server left some superseded rows `pending`. The upgrade changes these
rows to `skipped`. Their reason does not name the newer version.

An execution runs all its tasks on the version that it started with. When an
execution starts, the server pins it to the loaded version whose workflow made
its task rows. This stays so after another version becomes active. See
[Executions that are open at a change](../../explanation/engine/workflow-versioning/#executions-that-are-open-at-a-change).

The versions list takes the package name, not the workflow name. When no
package has the name, the `404 workflow_not_found` error names the packages
that hold a workflow of that name. When no workflow has the name either, the
error says so. The search reads only the tenant of the request.

- **Read a version**: `GET /v1/tenants/{tenant_id}/workflows/{name}/versions/{version}`
  gives the workflow detail of that version, in any state. The detail has its
  tasks, their dependencies and docs, the workflow doc and the build status.
  An execution runs on the version it started with, so its tasks and docs are
  there also after a newer version replaced it. The detail has no
  `priority`. For a missing version, or after a delete, the answer is
  `404 workflow_version_not_found`.
  `GET .../workflows/{package UUID}` gives an active row or a candidate only.
- **Activate** makes an earlier built version active, with no rebuild. The
  next reconcile pass puts the stored build back in service. The version that
  was active becomes superseded. A candidate that waits for a build becomes
  `skipped`. The package keeps its paused flag, as it does when a new version
  comes into service.
- **Delete** removes the row of the version and what the compilers built for
  it. After the delete, an agent fetch by a digest of the version finds
  nothing.
- A delete of the active version does not make an earlier version active. Use
  the activation route for that.
- While an execution that has not finished runs on the version, the server
  refuses a delete with `409 package_in_use`. Let the executions finish, or
  cancel them, then delete again.
- A refused delete and a delete of a missing version write no audit row. A
  later upload of the same bytes makes a new package row.

Each row of the versions list and the package detail carry `source`: the
[`[metadata] source`](../package-manifest/#metadata-source) of the version's
`package.toml` (`repository`, `commit`, `path`, `dirty`). It is absent for a
version with no source. `GET /v1/tenants/{tenant_id}/executions/{exec_id}`
has `packages`: each package version the execution runs on, from its pins
(`package_name`, `version`, `package_id`, `source`). A tenant with the
setting `refuse_dirty_packages` refuses an upload whose source has
`dirty = true`, with `400 dirty_package`. See
[Tenant settings](#tenant-settings).

### Named workflow instances

An instance is a stored, named set of params for a workflow, with an optional
cron schedule of its own. `cloacinactl instance` uses the same routes. The
server holds each fire to the priority limit of the creator at the time of the
fire.

### Backfills

A backfill runs a workflow one time for each fire time of a cron expression
in a range, oldest first. It has its own limit on active runs.
`cloacinactl backfill` uses the same routes. See
[Load History with a Backfill](../../how-to/service/load-history-with-a-backfill/).
A cancel gives no new interval a run, and active runs end on their own. A
retry makes a new backfill from the intervals that failed before the call.

A replica takes no interval of a workflow that it has not loaded. The backfill
waits until the replica loads the workflow.

## Executions

The execute route answers `404 workflow_not_loaded` when a version of the
workflow is in service and the replica still cannot load it. Two causes give
this answer: the server refused the package at load, or its load did not end
within 10 seconds.

### What started an execution

`GET /v1/tenants/{tenant_id}/executions/{exec_id}` has two fields that say
what started the execution:

- `trigger_origin` is `"manual"` for an execution that an operator started
  with the execute route or with a fire of a trigger by hand. It is `null`
  for each other execution. A row of the executions list has the same field.
- `trigger` is the schedule that started the execution: `id`,
  `schedule_type` (`cron`, `trigger` or `backfill`), `workflow_name`,
  `cron_expression` and `trigger_name`. `GET .../triggers/{name}` takes `id`
  for a `cron` or `trigger` schedule, and opens that schedule only. The
  values are those of the time when the schedule started the execution. They
  stay after a change or a delete of the schedule, for example when a new
  version of a package does not declare the trigger.

`trigger` is `null` for a manual execution and for an execution that no
schedule started.

### The executions list

`GET /v1/tenants/{tenant_id}/executions` gives the executions, newest first.
Each query parameter narrows the list:

| Parameter | Keeps the executions |
|---|---|
| `status` | with this status, for example `Failed` |
| `workflow` | of this workflow |
| `id_prefix` | whose id starts with these hex digits: 1 to 32, dashes where the id has them, in either case |
| `since` | that started at or after this RFC 3339 time |
| `until` | that started before this RFC 3339 time |
| `waiting` | with a task that waits, when `true` |

`limit` (1 to 1000, default 100) and `offset` page the list. `total` is the
count of every execution of the filter, not the size of the page. A bad
`id_prefix`, `since` or `until` is `400 invalid_request`.

Each row has two fields that say what needs a person:

- `failed_task` is the task that failed first: `id`, `task_name` and
  `last_error`. It is `null` when no task failed.
- `waiting_task` is the task that has waited longest. It has `id`,
  `task_name` and `wait_reason`, as on a task row (see
  [Task wait reasons](#task-wait-reasons)). `waiting_tasks` is the count of
  the tasks of the execution that wait. It is `null` when no task waits.

The server reads the page, the count, and the tasks of the page: three
queries for any page size.

### Priority

The execute route, an instance and a backfill take `priority`, 0 (the highest)
to 10. Two limits apply: the limit of the caller, and the
[limit of the tenant](#the-priority-limit-of-a-tenant). The server does not
refuse a priority above a limit. It gives the run the stricter limit, and says
so in `priority` (`{asked, given}`) and `priority_notice`. A fire of a trigger
by hand asks for no priority. Its answer has `priority_notice` on each execution
that the limit of the tenant holds.

### Cancel semantics

In one transaction, the server changes an execution that is `Pending`,
`Running` or `Paused` to `Cancelled`. It also changes each task of the
execution that has not ended (`NotStarted`, `Ready`, `Running`) to
`Cancelled`:

- A task that waits does not start.
- For a task that runs on an agent, the server stops its wait for the result
  at once. It tells the agent to stop the task. A later report of the agent
  changes nothing.
- A server with no agent fleet runs the task in its own process. The task
  stops at its next `await` after its next heartbeat (each 10 seconds). Code that does not wait, for example a long calculation or a
  Python function, runs to its end. Its result changes nothing: the task and
  the execution stay `Cancelled`.

The event log of the execution gets `workflow_cancelled`. If run-finished
notices are on for cancelled executions, the alert webhook gets one. The audit
record gets `execution.cancel`. The server does not change an execution that
has ended. The answer is then `200`, with `cancelled: false`.

### Task rows

`GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks` gives one row for
each task of an execution. The rows are in the byte order of the full task
name (`tenant::package::workflow::task`), so `Zip` comes before `a`. The order
is the same on Postgres and SQLite, and on each read.

### Task wait reasons

`wait_reason` on a task row says why a task waits while the agent fleet holds
it back: `{"code": "...", "message": "..."}`. It is `null` when the task does
not wait, when it is on an agent or runs, and after it ends. The message names
the tenant, the pool and the numbers.

| Code | The task waits because |
|---|---|
| `plugin_interface` | no agent of its tenant and pool loads the plugin interface version of the package |
| `no_agent` | no agent of its tenant and pool is live |
| `platform` | no agent of its tenant and pool runs on a platform the package is built for |
| `too_large` | it requests more CPU or memory than any agent of its pool holds |
| `no_capacity` | the agents that can run it have no free slot or no room for its requests |
| `agent_refused` | the agent it was sent to refused it: full or shutting down |
| `artifact_fetch` | the agent could not fetch the package artifact |
| `dispatch_retry` | the server could not read the tasks in flight or write the placement |
| `secret_keys` | its run binds a secret, and its agent has no one-time key left; the agent adds keys at its next heartbeat |
| `pool_at_max` | its pool is at its `max_agents`, and the autoscaler adds no agent for the work that waits |
| `tenant_agent_limit` | its tenant is at its agent limit, and the autoscaler adds no agent to the pool `default` |

The autoscaler writes `pool_at_max` and `tenant_agent_limit` on the waiting
tasks of the pool at each tick where the max stops a scale-up. It clears them
at the first tick where the max does not stop it. While a task has one of
these two codes, a hold of the dispatcher for `no_capacity` or `no_agent`
keeps it. A hold for another code replaces it, and the autoscaler does not
write over that code. Placement clears each code.

The task output route gives nothing for an `inline` task or for the in-process
executor. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/).

### Execution context

`GET /v1/tenants/{tenant_id}/executions/{exec_id}/context` gives the stored
context values of an execution. It needs `executions.read`, as the other
execution read routes.

- `context` is the context of the execution. While the execution runs, it is
  the context that the execution started with. When the execution ends, it is
  the context of the task that ended last.
- `tasks` has one row for each task that ended, in task name order. `context`
  is the context of the last attempt of the task. It is `null` when the task
  returned an empty context.

Each context has `value`, `size_bytes`, `truncated` and `redacted`.

The server does not give a secret value in clear:

- Each string that holds a field value of a stored secret of the tenant
  becomes `{"$redacted": "secret"}`. An object with a key that holds such a
  value becomes the marker as a whole.
- The top-level value of each encrypted input of the workflow becomes
  `{"$redacted": "encrypted_input"}`.
- `redacted` gives the JSON pointer of each marker.

A `{"$secret": "<name>"}` binding never puts a value in a context. The
context keeps the binding names under `__cloacina_secret_refs__`, and the
route gives them. When the tenant has stored secrets and the server has no
`CLOACINA_SECRET_KEK`, the server cannot check the values and answers `500`.

The answer has two caps:

| Cap | Value | A context over the cap |
|---|---|---|
| `max_context_bytes` | 1 MiB | comes with `truncated: true`, its size, and `value: null` |
| `max_total_bytes` | 4 MiB, the sum of the contexts with values | the next contexts come with `truncated: true` |

No setting changes the caps. The answer gives them in `max_context_bytes`
and `max_total_bytes`.

## Triggers and graphs

- `name` in a trigger route can be the trigger name or the workflow name. A
  fire starts each workflow that the trigger drives, one time each, and marks
  the runs `manual`. It skips the paused workflows and names them in
  `skipped_paused`. When each of them has a pause, nothing starts and the answer
  is `409 workflow_paused`.
- `not_started` in the answer of a fire has each other workflow that did not
  start, with `workflow_name`, `code` and `error`. The code is
  `workflow_not_loaded` or `execution_failed`, as for the execute route. When
  no workflow starts, the answer is an error with that code. It is `404` when
  this server could not load them, and `400` when the start of one of them
  failed. Its message names each workflow and the reason.
- The read, pause and resume routes (`GET .../triggers/{name}`,
  `POST .../triggers/{name}/pause` and `.../resume`) also take the schedule
  `id` of a row of the trigger list. An id names one cron schedule or trigger.
  A name names the newest schedule that has it. A workflow with two cron
  schedules (the schedule of its package and a named instance) has one
  workflow name for both. Only the id tells them apart.
- The graph routes take the tenant from the key. The authorization policy of
  each accumulator filters the accumulator list. A reactor with no bound graph
  is in the reactor list, but not in the graph list.

### GET /v1/health/{reactors|accumulators}/{name}/interface

The declared input interface: the typed slots that an operator gives to
`fire_with` or `inject`. The slot schema comes from the boundary type when the
type derives `schemars::JsonSchema`. Otherwise `schema` is the empty schema
`{}`, which accepts any value. The trigger interface has the same slot shape.

## Tenant agent fleet

These routes set a `desired_count`: the target that the
[fleet actuator](../../explanation/service/execution-agent-fleet/#pluggable-actuators--substrate-guard)
and the autoscaler reconcile to. They do not start containers. Only a
platform admin key can set the limit: a tenant cannot increase its own limit.

`POST /v1/tenants` sets the `desired_count` of the new tenant to
`min(CLOACINA_INITIAL_AGENTS, CLOACINA_DEFAULT_MAX_AGENTS)`. The defaults give
`min(1, 4) = 1`. `0` turns this off. If this step fails, the server logs a
warning and still creates the tenant.

### Agent pools

The managed agents of a tenant are in
[pools](../../explanation/service/execution-agent-fleet/#agent-pools). Each
tenant has the pool `default`. The limits and fleet routes are for `default`.

A task that names a pool runs only on the agents of that pool. A task with no
pool runs on `default`. See
[placement](../../explanation/service/execution-agent-fleet/#how-a-task-is-placed).

- The `cpu_limit` and `memory_limit` of a pool give the size of one of its
  agents. If the pool sets no limit, its requests give the size. This size is
  the total that the agent reports, and the most that a task of the pool can
  request.
- A changed setting replaces the agents of the pool one by one, at the next
  tick of the actuator.
- A pool delete needs `max_agents` 0 and no live agent. The server deletes the
  Deployment and the NetworkPolicy of the pool. The ServiceAccount stays. For
  `default`, the call clears the settings, and the pool stays.

## Execution-Agent Fleet

The agents call the `/v1/agent/*` routes. Usual API clients do not use them.

- Only a key of role `agent` holds `agent.act`. A platform admin key cannot
  act as an agent. The handlers limit the work to the tenant of the caller.
- An agent belongs to the key that registered it. A register with an
  `agent_id` that another tenant or another key holds gets
  `409 agent_id_taken`. With no `agent_id`, the server gives a new one.
- A call for an agent that another key holds gets `403 agent_access_denied`.
- A result changes the task state only when it comes from the agent of the
  work packet, with the `dispatch_id` of the packet.

See [who may act as an agent](../../explanation/service/execution-agent-fleet/#who-may-act-as-an-agent)
and [Deploy an Execution-Agent Fleet](../../how-to/service/deploy-an-execution-agent-fleet/).

## Operational Caveats

These are failure modes and rules of the server that are not easy to see.
Know them before you deploy `cloacina-server`.

### Authentication cache

- The key cache is an LRU cache with **256 entries and a 30-second time to
  live**. A change to a key shows only after the time to live.
- These operations send a revocation notice: a key revoke, a logout, a
  refresh and a tenant delete. When the notice arrives, each replica clears
  its **full** cache, not only the revoked key.
- Thus a revocation applies on each replica at once. The next requests fill
  the cache again, so the database gets more key queries for a short time.
- A replica whose notice listener is down refuses the key within the
  30-second time to live.

### WebSocket tickets

- A ticket is **single use**, with a 60-second time to live. If a client gets
  a ticket and does not upgrade, the ticket expires. A retry needs a new
  ticket.
- The server stores tickets in its database, so a ticket works on each server
  replica. At each issue, the server deletes the expired tickets.

### Tenant database isolation

- **A runner for each tenant.** Each tenant has its own `DefaultRunner`, with
  its own scheduler loop, executor pool and database pool. `TenantRunnerCache`
  holds it from the server start until the tenant delete. A workflow
  execution writes to the schema of the tenant, not to `public`.
- **Triggers for each tenant.** The trigger routes use the `Database` of the
  tenant from `TenantDatabaseCache`. Thus their SQL reads the `schedules`
  table of the tenant, not a shared table.
- **Cache eviction at a tenant delete.** The tenant delete evicts the tenant
  from the two caches. You do not need to restart the server.
- **`SET search_path` fails closed.** A connection of a tenant sets
  `search_path` to the schema of the tenant only. If `SET search_path` fails,
  the connection fails. It does not fall back to `public`.

### Request handling

- All routes share one body limit: the package upload limit
  (`--max-package-bytes`, 100 MiB by default) plus 64 KiB for the multipart
  framing. No route has its own limit.
- The server sets **no request timeout**. Use the timeouts of the operating
  system or of a reverse proxy.
- **Database admin operations are synchronous.** A tenant create or delete
  blocks the request handler until it ends. Large schemas or a slow database
  can cause client timeouts. Provisioning has no background path.

### Bootstrap key

- At a start with no live platform admin key in the database (not revoked,
  not expired, `is_admin = true`), the server makes a platform admin key. If
  you give `--bootstrap-key`, it uses that value.
- The server writes the plaintext to `~/.cloacina/bootstrap-key` with mode
  `0600`, over an older file. **The server never logs the plaintext.** Read it
  from the file. You cannot get it in another way later.
- While a live platform admin key exists, the server does not make a bootstrap
  key. Tenant keys do not count.
- To rotate the bootstrap key, make a new key with `POST /v1/auth/keys` and
  `"platform_admin": true`, store it, then revoke the old key. The server does
  not revoke the last live platform admin key (`409 last_platform_admin_key`).

### Signature verification

The server does **not** sign packages. The publisher signs with its own
private key (`cloacinactl package pack --sign`, `package publish --sign`), and
sends the signature with the upload. The server checks it in this order:

1. With `--require-signatures`, the server refuses an upload with no
   `signature` field: `403 signature_required`. Without it, an upload with no
   signature passes. In the two cases, the server checks a signature that the
   upload sends.
2. A field that is not a detached signature, or that names a version or an
   algorithm that the server does not know, gets `400 malformed_signature`.
3. The server compares the hash in the signature with the bytes of the same
   request. A signature for other bytes gets `403 package_tampered`.
4. The server looks for the signer in the [trusted keys](#trusted-keys) of the
   tenant in the path first. Then, if `--verification-org-id` has a value, it
   looks in the trusted keys of that verification org. The first list that
   holds the key as a live key decides. With no `--verification-org-id`, each
   tenant trusts only its own keys. A signer in neither list gets
   `403 untrusted_signer`. A signer that a list holds only as revoked gets
   `403 signer_revoked`.
5. The server verifies the signature with the trusted key. A signature that
   does not verify gets `403 invalid_signature`.

The server stores the signature of an accepted upload in the schema of the
tenant, with the owner of its key list. With
`--require-signatures`, the server verifies each package again when it loads
the package. A revoke of a key does not unload a loaded package. See
[Require signed packages](../../how-to/service/require-signed-packages/#how-the-server-checks-a-package-at-load).

### Metrics endpoint

- `/metrics` is **public**: it needs no key. By default it is on the API port,
  so each client that can reach the API can read it.
- To limit access, set `--metrics-bind` to move it to a separate address.
  Then limit who can reach that address, for example with a NetworkPolicy, a
  firewall rule, or a loopback address with a local scraper.

### Graph supervision

- Every 5 seconds, the graph scheduler restarts the accumulator and reactor
  tasks that crashed. A task that crashes stays down until the next check.
  The `health` field of a graph gives its state.

## See Also

- [Server flags](../server-flags/): the flags of `cloacina-server`.
- [DatabaseAdmin API](../database-admin/): how the server provisions a tenant.
- [Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/): the design of the schema isolation.
- [The reconciler](../../explanation/service/reconciler-pipeline/): how the server loads and unloads packaged workflows.
