---
title: "HTTP API Reference"
description: "Complete REST API reference for the Cloacina API server (cloacinactl server start)"
sidebar:
  order: 6
---

The [HTTP API specification](../http-api-spec/) gives each route with its parameters, its bodies and its error codes. The server generates it.

The server (`cloacina-server`, started with `cloacinactl server start`) has a
REST API. Use it to manage API keys, tenants, workflows, executions and
triggers, and to read the health of computation graphs.

Each route that needs a key is under the `/v1/` prefix. The probes `/health`,
`/ready` and `/metrics`, and `/openapi.json`, are at the root and need no key.
The old name of the server command is `cloacinactl serve`.

## Rules for each response

These rules apply to each route on this page. The route sections do not
repeat them.

### Error envelope (`ApiError`)

An error response of a route handler has this JSON body:

```json
{
  "error": "human-readable message",
  "code": "machine_readable_code"
}
```

Some error examples on this page show only `error` or only `code`. **The real
body always has the two fields.** [API Error Envelope](../api-error-envelope/)
lists each code by route and status, and gives retry advice. Most routes that
read a JSON body send the plain-text rejection of the web framework for a body
that they cannot read; that page tells which routes do not.

### `500` responses

A `500` body never holds the text of a database error or of another internal
error. It holds a fixed message, for example
`internal error: failed to list tenants; the server log has the detail under this response's x-request-id`,
and the code `internal_error`. The server logs the cause at error level with the
`request_id` of the `x-request-id` header of the response.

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

### Live execution events (WebSocket)

The server streams live execution events through the WebSocket delivery
endpoint, not through server-sent events. `cloacinactl execution events
--follow` gets a single-use WebSocket ticket (`POST /v1/auth/ws-ticket`). It
connects to the delivery endpoint for `exec_events:<execution_id>` and shows
the events until you stop it. For the events up to now, read
`GET /v1/tenants/{tenant_id}/executions/{exec_id}/events`. See
[WebSocket Protocol](../websocket-protocol/) for the envelope and the ticket
flow.

## Authentication

Each route except the public routes needs a valid API key as a Bearer token:

```
Authorization: Bearer clk_a1b2c3d4e5f6...
```

**Key format:** An API key has the prefix `clk_` and then a cryptographically random string.

**Validation steps:** The authorization middleware of the `/v1` routes does these steps:

1. It reads the `Authorization: Bearer <key>` header.
2. It hashes the key with SHA-256.
3. It looks in the least-recently-used (LRU) key cache (256 entries, 30-second time to live).
4. If the cache does not have the key, it looks in the database.
5. It checks the permission of the route for the role of the key, and the tenant of the path.
6. If the checks pass, it gives the key to the handler.

The roles and the permission of each route are in
[Authorization: Routes and Roles](../authorization/).
A key of a tenant gets `403 tenant_access_denied` on a route of another tenant.
A key whose role does not hold the permission gets `403 insufficient_permissions`.
A platform route gets `403 admin_required` for a key that is not a platform
admin key (`is_admin = true`).

**Error responses:**

| Status | Body | Cause |
|---|---|---|
| `401` | `{"error": "missing or malformed Authorization header"}` | No `Authorization` header or not `Bearer` scheme |
| `401` | `{"error": "invalid or revoked API key"}` | Key not found or has been revoked |
| `401` | `{"error": "the API key has expired", "code": "key_expired"}` | The key's `expires_at` has passed |
| `500` | `{"error": "internal error during authentication"}` | Database error during validation |

## Public Endpoints

These routes need no key.

### GET /health

The liveness check. It always returns `200`. `version` is the release of the server.

**Response:** `200 OK`

```json
{"status": "ok", "version": "0.12.0"}
```

### GET /ready

The readiness check, for the health of the platform only. It checks two
things: the database connection pool is healthy, and the embedded Python
runtime is usable. A computation graph that crashed does not make the server
not ready. See `GET /v1/health/graphs` for the graphs.

**Response:** `200 OK`

```json
{"status": "ready"}
```

**Response:** `503 Service Unavailable` — database path

```json
{"status": "not ready", "reason": "database unreachable"}
```

**Response:** `503 Service Unavailable` — Python runtime path

```json
{"status": "not ready", "reason": "python runtime unavailable; restart required"}
```

The second reason means that a package import hung and blocked the embedded
Python interpreter. Only a restart of this process makes it usable again.
`/ready` needs no key, so `reason` is one of these two fixed strings and never
names a package. The server log names the package, in the
`PYTHON RUNTIME WEDGED` error line.

### GET /metrics

The Prometheus metrics endpoint. It needs no key.

By default it is on the main listener. If the server runs with
`--metrics-bind <ADDR>` (environment variable `CLOACINA_METRICS_BIND`), only
that address serves `/metrics`, and the main listener answers `404 Not Found`
for it. The metrics listener serves no other route.

**Response:** `200 OK` with `Content-Type: text/plain; version=0.0.4; charset=utf-8`

```
# TYPE cloacina_api_requests_total counter
cloacina_api_requests_total{method="GET",status="200"} 12
```

### GET /openapi.json

The machine-readable OpenAPI document of the server. The server makes it from
the `utoipa` annotations of the handlers. The `cloacina-server emit-openapi`
subcommand prints the same document to stdout. This subcommand is on the
server binary, not on `cloacinactl`, and it needs no database. The repository
has a copy at `docs/public/openapi.json`. `angreal docs spec-check` fails when
the copy and the server are different.

**Response:** `200 OK` with `Content-Type: application/json`: the OpenAPI document.

:::note
`openapi.json` does not have all routes of this page. These route families are
not in it: `/metrics`, `/openapi.json`, the tenant fleet
(`/v1/tenants/{tenant_id}/fleet*`), the tenant limits
(`/v1/tenants/{tenant_id}/limits`), the agent protocol (`/v1/agent/*`), the
OIDC login pair (`/v1/auth/oidc/login`, `/v1/auth/callback`), and the
WebSocket routes (`/v1/ws/*`). This page has all routes. The OpenAPI document
is the part that a machine checks.
:::

## Login and Sessions

These routes start and manage a login session. The **login** routes are
**public**: the caller has no key yet, and the route makes one. The
**session** routes act on the key of the caller and need that key.

| Method | Path | Auth | Purpose |
|--------|------|------|---------|
| `POST` | `/v1/auth/local/login` | Public | Exchange the credentials of a local account for API keys. Returns the memberships: one key for each tenant of the account. Too many failed attempts get `429 login_throttled` with a `Retry-After` header. |
| `GET`  | `/v1/auth/oidc/login` | Public | Start the OpenID Connect (OIDC) authorization-code flow. Sends the browser to the identity provider. Without an OIDC configuration (`CLOACINA_OIDC_ISSUER`), it answers `501 oidc_disabled`. |
| `GET`  | `/v1/auth/callback` | Public | The OIDC redirect target. Validates the ID token, maps the claims to tenants and roles through `CLOACINA_OIDC_MAP`, and makes one key for each matched tenant. Returns the memberships as JSON. If `CLOACINA_OIDC_SUCCESS_REDIRECT` is set, it sends the browser to the UI with the memberships in the URL fragment. |
| `POST` | `/v1/auth/refresh` | Any key that holds `session.self` | Refresh the login session of the caller. A key that no login made gets `400 not_refreshable`. |
| `POST` | `/v1/auth/logout` | Any key that holds `session.self` | End the login session of the caller. |
| `GET`  | `/v1/auth/whoami` | Any key that holds `session.self` | Return the tenant and the role of the caller, so a UI can show or hide the write and admin controls. |

The `agent` role does not hold `session.self`. See
[Configure OIDC / SSO login](../../how-to/service/configure-oidc-sso/)
for the setup of the identity provider and the claim mapping.

## Key Management

### POST /v1/auth/keys

Create an API key. The response holds the plaintext key one time only. You cannot get it again. This route needs a platform admin key.

Without `platform_admin`, the key belongs to the tenant `public`. With `"platform_admin": true`, the key has no tenant, the role `admin` and `is_admin = true`, like the bootstrap key. Use it to rotate the bootstrap key:

1. Make a new platform admin key.
2. Store it.
3. Revoke the old key.

**Request:**

```json
{
  "name": "ops-admin",
  "role": "admin",
  "platform_admin": true
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes | Human-readable name for the key |
| `role` | string | yes | Key role. Lowercase string: `"admin"`, `"write"`, `"read"` or `"agent"`. A request with no `role`, or an unknown one, answers `400`. |
| `platform_admin` | boolean | no | Default `false`. `true` makes a platform admin key; `role` must then be `"admin"`, else `400`. |
| `expires_at` | string | no | When the key expires: an RFC 3339 time in the future. After it the key is answered `401` `key_expired`. Not set: the key does not expire. A past time or a value that is not RFC 3339 answers `400` `invalid_expires_at`. The response and the key lists carry `expires_at` (`null` for none). Also on `POST /v1/tenants/{tenant_id}/keys`. |

| `max_priority` | integer or null | no | The highest [priority](../../explanation/priority/#a-limit-on-a-key) that the key may set, 0 (the highest) to 10. See `PATCH /v1/tenants/{tenant_id}/keys/{key_id}`. |

:::note
The request field is `role`. The response field is `permissions`. They hold
the same value (for example `"admin"`). The two names stay for backward
compatibility. Send `role` in a request, and read `permissions` in a response.
:::

**Response:** `201 Created`

```json
{
  "id": "f47ac10b-58cc-4372-a567-0e02b2c3d479",
  "name": "ops-admin",
  "key": "clk_a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6",
  "permissions": "admin",
  "tenant_id": null,
  "is_admin": true,
  "created_at": "2026-04-02T14:30:00+00:00",
  "expires_at": null,
  "max_priority": null
}
```

The audit row of the call (`key.create`) names the caller and the ID of the new key. Its detail has `platform_admin`.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "a key request needs a name and a role ...", "code": "invalid_request"}` | No `role`, an unknown role, or a body that is not a key request |
| `400` | `{"code": "invalid_request"}` | `platform_admin` with a role other than `admin` |
| `400` | `{"code": "invalid_expires_at"}` | `expires_at` is not an RFC 3339 time, or it is not in the future |
| `403` | `{"error": "admin access required", "code": "admin_required"}` | The caller is not a platform admin key |
| `500` | `{"error": "failed to create API key"}` | Database error |

### POST /v1/auth/ws-ticket

Exchange an API key for a single-use WebSocket ticket. Give the ticket as the `?token=` query parameter of a WebSocket upgrade request. Then the API key does not appear in a URL. Each key that holds `ws.ticket` can get a ticket (each role).

**Storage and lifetime:** The server stores each ticket in its database, with
a **60-second time to live**. Each server replica can consume a ticket that any
replica issued. A ticket is single use: the first WebSocket upgrade that gives
it consumes it. At each issue, the server deletes the expired tickets. If you
get a ticket and do not use it, it expires. Get a new ticket for each
connection.

**Request:** The API key in the `Authorization` header. No request body.

**Response:** `200 OK`

```json
{
  "ticket": "a3f8c1d2-b4e5-6789-0abc-def123456789",
  "expires_in_seconds": 60
}
```

See [WebSocket Protocol](../websocket-protocol/) for the use of a ticket in the upgrade.

### GET /v1/auth/keys

List all API keys. The response has no hashes and no plaintext keys. This route needs a platform admin key.

**Response:** `200 OK`: the `{items, total}` envelope.

```json
{
  "items": [
    {
      "id": "f47ac10b-58cc-4372-a567-0e02b2c3d479",
      "name": "ci-deploy",
      "permissions": "admin",
      "tenant_id": "public",
      "is_admin": false,
      "created_at": "2026-04-02T14:30:00+00:00",
      "revoked": false,
      "expires_at": null,
      "max_priority": null
    }
  ],
  "total": 1
}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `403` | `{"error": "admin access required", "code": "admin_required"}` | The caller is not a platform admin key |
| `500` | `{"error": "failed to list API keys"}` | Database error |

### DELETE /v1/auth/keys/{key_id}

Revoke an API key. This route needs a platform admin key. Each server replica clears its key cache when the revocation notice arrives, so the key stops at once on each replica.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `key_id` | UUID | The key's unique identifier |

**Response:** `200 OK`

```json
{"status": "revoked", "id": "f47ac10b-58cc-4372-a567-0e02b2c3d479"}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "invalid key ID format"}` | `key_id` is not a valid UUID |
| `404` | `{"error": "key not found or already revoked"}` | Key does not exist or was already revoked |
| `409` | `{"code": "last_platform_admin_key"}` | The key is the last live platform admin key. Make another one first. |
| `500` | `{"error": "failed to revoke API key"}` | Database error |

### POST /v1/tenants/{tenant_id}/keys

Create an API key of a tenant. This route needs `keys.manage` in `{tenant_id}`: an `admin` key of the tenant, or a platform admin key.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier (schema name) |

**Request:**

```json
{
  "name": "acme-worker",
  "role": "write"
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes | Human-readable name for the key |
| `role` | string | yes | Key role: `"admin"`, `"write"`, `"read"` or `"agent"`. A request with no `role`, or an unknown one, answers `400`. Give `"agent"` to the key of an agent. |
| `platform_admin` | boolean | no | Must be absent or `false`: a tenant key is never a platform admin key. `true` answers `400`. |
| `expires_at` | string | no | The same as on `POST /v1/auth/keys`. |
| `max_priority` | integer or null | no | The same as on `POST /v1/auth/keys`. |

**Response:** `201 Created`

```json
{
  "id": "b58cc437-2a56-70e0-2b2c-3d479f47ac10",
  "name": "acme-worker",
  "key": "clk_x9y8z7w6v5u4t3s2r1q0p9o8n7m6l5k4",
  "permissions": "write",
  "tenant_id": "tenant_acme",
  "is_admin": false,
  "created_at": "2026-04-02T15:00:00+00:00",
  "expires_at": null,
  "max_priority": null
}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"code": "invalid_request"}` | No `role`, an unknown role, or `platform_admin: true` |
| `403` | `{"code": "tenant_access_denied"}` | The caller is a key of another tenant |
| `403` | `{"code": "insufficient_permissions"}` | The role of the caller does not hold `keys.manage` |
| `500` | `{"error": "failed to create API key"}` | Database error |

### GET /v1/tenants/{tenant_id}/keys

List the API keys of a tenant. This route needs `keys.manage` in
`{tenant_id}`: an `admin` key of the tenant, or a platform admin key. The
response has no hashes and no plaintext keys.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier (schema name) |

**Response:** `200 OK`: the shape of `GET /v1/auth/keys`, with only the keys of the tenant.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `403` | `{"code": "tenant_access_denied"}` or `{"code": "insufficient_permissions"}` | The caller is not an `admin` key of `{tenant_id}` and not a platform admin key |
| `500` | `{"error": "failed to list API keys"}` | Database error |

### PATCH /v1/tenants/{tenant_id}/keys/{key_id}

Set or clear the highest [priority](../../explanation/priority/#a-limit-on-a-key)
that a key of the tenant may set (CLOACINA-T-1123). This route needs
`keys.manage` in `{tenant_id}`. The key must belong to `{tenant_id}` and must
not be revoked.

**Request body:**

```json
{ "max_priority": 2 }
```

`max_priority` is 0 (the highest) to 10, or `null`. With `null`, the key gets
the default of its role. The new limit applies to the next request of the key
on each server. It also applies to the next run of each package and schedule
that the key set a priority for.

**Response:** `200 OK` — the key, in the shape of one row of the key list,
with its new `max_priority`.

**Errors:**

| Status | Code | Cause |
|---|---|---|
| `400` | `invalid_priority` | `max_priority` above 10 |
| `400` | `invalid_request` | A `read` or `agent` key, or a body that is not a key update |
| `403` | `priority_above_limit` | A limit better than the caller's own |
| `404` | `key_not_found` | No such live key in this tenant |

`POST /v1/auth/keys` and `POST /v1/tenants/{tenant_id}/keys` take the same
`max_priority` field, with the same checks.

### DELETE /v1/tenants/{tenant_id}/keys/{key_id}

Revoke an API key of a tenant. This route needs `keys.manage` in
`{tenant_id}`. The handler also checks that the key belongs to `{tenant_id}`.
Thus a tenant admin cannot revoke a key of another tenant.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier (schema name) |
| `key_id` | UUID | The key's unique identifier |

**Response:** `200 OK`

```json
{"status": "revoked", "id": "f47ac10b-58cc-4372-a567-0e02b2c3d479"}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"code": "invalid_key_id"}` | `key_id` is not a UUID |
| `403` | `{"code": "tenant_access_denied"}` or `{"code": "insufficient_permissions"}` | The caller is not an `admin` key of `{tenant_id}` and not a platform admin key |
| `404` | `{"error": "key not found in this tenant"}` | The key belongs to another tenant |
| `404` | `{"error": "key not found or already revoked"}` | The key does not exist, or it is revoked |

## Local Accounts

A local account is a user name and a password in a tenant. The account logs in
with `POST /v1/auth/local/login` (see [Login and Sessions](#login-and-sessions))
and gets API keys. Each management route needs `accounts.manage` in
`{tenant_id}`: an `admin` key of the tenant, or a platform admin key.

| Method | Path | Auth | Purpose |
|--------|------|------|---------|
| `POST` | `/v1/tenants/{tenant_id}/accounts` | `accounts.manage` | Create a local account in the tenant. |
| `GET`  | `/v1/tenants/{tenant_id}/accounts` | `accounts.manage` | List the tenant's local accounts. |
| `DELETE` | `/v1/tenants/{tenant_id}/accounts/{account_id}` | `accounts.manage` | Disable a local account. |
| `POST` | `/v1/tenants/{tenant_id}/accounts/{account_id}/password` | `accounts.manage` | Reset an account's password. |

**Errors** (all four): `403 tenant_access_denied` or `403 insufficient_permissions`
when the caller is not an `admin` key of `{tenant_id}` and not a platform admin
key. `400 invalid_account_id` when `account_id` is not a UUID. `404
account_not_found` when the tenant has no such account. `400 invalid_request`
when the role of a new account is not `read`, `write` or `admin`.

## Tenant Management

Each tenant is a separate PostgreSQL schema. Each tenant has its own schema, database user, permissions and migrations.

:::note
The `tenant_id` of a URL path (for example `/v1/tenants/{tenant_id}/workflows`) is the `name` that `POST /v1/tenants` created.
:::

### POST /v1/tenants

Create a tenant. This route needs a platform admin key.

**Request:**

```json
{
  "name": "tenant_acme",
  "description": "ACME Corp production tenant",
  "password": null
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `name` | string | yes | The tenant identifier. It is also the PostgreSQL schema name **and** the database user name. Use letters, digits and underscores only. The server checks the name. |
| `description` | string | no | A description for operators. The create response returns it. |
| `password` | string | no | The database password. If you omit it or set `null`, the server makes a password of 32 characters. |

:::caution
The server does not accept the old body `{schema_name, username, password}`.
Send `{name, description?, password?}`. The server makes the schema name and
the database user name from `name`.
:::

**Response:** `201 Created`

```json
{
  "name": "tenant_acme",
  "username": "tenant_acme",
  "description": "ACME Corp production tenant"
}
```

:::note
The response **never** holds the tenant password, also when the server made it. The API does not give the password. If you need it, send your own `password` in the request, or get it with the database admin tools.
:::

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `tenant_creation_failed` | The name is not a valid tenant name. The message says why. |
| `403` | `admin_required` | The caller is not a platform admin key. |
| `409` | `tenant_exists` | A tenant of this name exists. The message is `tenant '<name>' already exists`. |
| `409` | `tenant_namespace_taken` | A tenant of another name has this name's Kubernetes namespace (`cloacina-tenant-<t>`): the two names differ only in case, in `_` runs at the ends or inside, or after the 47th character. The message names the other tenant and the namespace. |
| `500` | `internal_error` | The database refused or failed the create. The body holds a fixed text; the cause is in the server log under the response's `x-request-id`. |

### GET /v1/tenants

List all tenants. This route needs a platform admin key.

**Response:** `200 OK`: the `{items, total}` envelope.

```json
{
  "items": [
    {"name": "tenant_acme"},
    {"name": "tenant_globex"}
  ],
  "total": 2
}
```

**Errors:**

| Status | Body |
|---|---|
| `403` | `{"code": "admin_required"}` |
| `500` | `{"error": "internal error: <operation>; the server log has the detail under this response's x-request-id"}` |

### DELETE /v1/tenants/{schema_name}

Remove a tenant with the **teardown steps**. This route needs a platform admin key.

The server does the steps in this order. Each step writes a structured audit
event with its duration:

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
idempotent, so a retry continues from the failed step. The caller gets one
`200` when all steps succeed, or one error response.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `schema_name` | string | The tenant's schema name |

**Response:** `200 OK`

```json
{
  "status": "removed",
  "schema_name": "tenant_acme",
  "revoked_keys": 3,
  "runner_evicted": true,
  "db_cache_evicted": true
}
```

`revoked_keys` is the number of API keys that step 1 revoked.
`runner_evicted` and `db_cache_evicted` are `true` if the cache had an entry
for the tenant. `false` means that the cache had no entry. The teardown is
still successful.

**Errors** (envelope as in [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `tenant_removal_failed` | The name is not a valid tenant name. The server did no step. |
| `403` | `admin_required` | The caller is not a platform admin key. |
| `500` | `internal_error` | A step failed. The earlier steps stay done. A retry is safe. The server log has the cause under the `x-request-id` of the response. |

## Tenant Secrets

The encrypted [secrets](../../explanation/service/secrets/) of a tenant. A
secret is a named set of named fields. A workflow refers to a secret by its
name. **Each of the five routes needs `secrets.manage` in `{tenant_id}`**: an
`admin` key of the tenant, or a platform admin key. Each route returns
`503 secrets_not_configured` when the server has no valid
`CLOACINA_SECRET_KEK`. **The reads give metadata only**: names, field names and
times, never a plaintext or encrypted value.

| Method + path | Purpose |
|---|---|
| `POST /v1/tenants/{tenant_id}/secrets` | Create a secret from a `{ "name": ..., "fields": { field: value, ... } }` body. Returns `201` with metadata only. `409 secret_exists` if the name is taken. |
| `GET /v1/tenants/{tenant_id}/secrets` | List secret metadata (names, field names, timestamps). No values. |
| `GET /v1/tenants/{tenant_id}/secrets/{name}` | One secret's metadata. No values. `404 secret_not_found` if absent. |
| `PUT /v1/tenants/{tenant_id}/secrets/{name}` | Rotate values in place from a `{ "fields": { ... } }` body. Returns metadata only; the next fire sees the new value. `404 secret_not_found` if absent. |
| `DELETE /v1/tenants/{tenant_id}/secrets/{name}` | Delete a secret. `404 secret_not_found` if absent. |

A metadata response has `id`, `name`, `field_names`, `created_at` and
`updated_at`. See [Manage Secrets](../../how-to/service/manage-secrets/).

## Trusted Keys

The keys that a tenant trusts for [package signing](../../how-to/service/security/package-signing/).
A trusted key is an Ed25519 public key. An upload with a signature passes when
its signer is a live trusted key of the tenant. It also passes when the signer
is a live trusted key of the server-wide verification org
(`--verification-org-id`), if the server has one. See
[Signature verification](#signature-verification).

**Each of the three routes needs the permission `trusted_keys.manage` in `{tenant_id}`**:
a tenant `admin` key for its own tenant, a platform admin key for any tenant.
A key of another tenant gets `403 tenant_access_denied`; a `read`, `write` or
`agent` key gets `403 insufficient_permissions`.

| Method + path | Purpose |
|---|---|
| `POST /v1/tenants/{tenant_id}/trusted-keys` | Add a public key. Returns `201` with the key. |
| `GET /v1/tenants/{tenant_id}/trusted-keys` | List the tenant's keys, oldest first, in the `{items, total}` envelope. A revoked key stays in the list, marked. |
| `DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}` | Revoke a key of this tenant. Returns `200` with `{"status": "revoked", "id": "<key_id>"}`. |

### POST /v1/tenants/{tenant_id}/trusted-keys

**Request body:** the key in exactly one of the two forms.

| Field | Type | Description |
|---|---|---|
| `public_key_pem` | string | The public key as PEM (`-----BEGIN PUBLIC KEY-----`, Ed25519 SubjectPublicKeyInfo). |
| `public_key` | string | The raw 32-byte public key as 64 hexadecimal characters. |
| `name` | string, optional | A name for the key, at most 255 bytes. |

```bash
curl -X POST http://localhost:8080/v1/tenants/tenant_acme/trusted-keys \
  -H "Authorization: Bearer clk_a1b2c3d4..." \
  -H "Content-Type: application/json" \
  -d "{\"name\": \"release-key-v1\", \"public_key_pem\": $(jq -Rs . < release-key.pub.pem)}"
```

**Response:** `201 Created`

```json
{
  "id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "fingerprint": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
  "name": "release-key-v1",
  "trusted_at": "2026-11-26T18:04:11+00:00",
  "revoked": false,
  "revoked_at": null
}
```

`fingerprint` is the SHA-256 of the public key, as hexadecimal. A signature
names its signer by this value. A revoke takes the `id`. A row of the list has
the same fields.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_request` | Neither key field, both key fields, or a name longer than 255 bytes. |
| `400` | `invalid_public_key` | The PEM is not an Ed25519 public key, or `public_key` is not 64 hexadecimal characters. |
| `409` | `trusted_key_exists` | The tenant already has this key, live or revoked. A revoked key cannot be added again. |

### DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}

Revokes the key. After the revoke, no upload with this signer passes, unless
the verification org also trusts the same key. The row stays, with
`revoked: true`.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_key_id` | `key_id` is not a UUID. |
| `404` | `trusted_key_not_found` | No key with this id in this tenant. The id of another tenant's key gives the same answer, and that key is not revoked. |

An add and a revoke each write a row to the audit record
(`trusted_key.add`, `trusted_key.revoke`); the list writes none.

## Audit

The audit record: who did what, when, and in which tenant. The server writes
one row for each management action after it succeeds, and one row for each
authorization refusal of such an action.
[Read the Audit Record](../../how-to/service/security/audit-record/) lists the
actions and the meaning of each field.

| Method + path | Auth | Purpose |
|---|---|---|
| `GET /v1/tenants/{tenant_id}/audit` | `audit.read` in the tenant (an `admin` key of the tenant) | The rows of one tenant, newest first. |
| `GET /v1/audit` | Platform admin key | All rows, newest first. `?tenant=` gives only the rows of one tenant. |

**Query fields** (all optional):

| Field | Type | Description |
|---|---|---|
| `tenant` | string | Only rows of this tenant. Read by `GET /v1/audit` only. |
| `action` | string | Only rows with this action, for example `package.upload`. |
| `actor` | string | Only rows whose key id, key name or identity equals this. |
| `since` | RFC 3339 time | Only rows at or after this time. |
| `until` | RFC 3339 time | Only rows before this time. |
| `limit` | integer | Page size, `1..=200`. Default `50`. |
| `cursor` | integer | The `next_cursor` of the page before: only older rows are returned. |

**Response:** `200 OK`

```json
{
  "items": [
    {
      "id": 4212,
      "created_at": "2026-11-25T10:00:00+00:00",
      "tenant_id": "tenant_acme",
      "actor_key_id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
      "actor_key_name": "oidc:https://idp.example:sub-123",
      "actor_identity": "oidc:https://idp.example:sub-123",
      "action": "package.upload",
      "target_kind": "package",
      "target": "d290f1ee-6c54-4b01-90e6-d701748f0851",
      "outcome": "ok",
      "detail": {
        "package_name": "etl_pipeline",
        "version": "1.2.0",
        "content_hash": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "size_bytes": 18234
      }
    }
  ],
  "total": 1,
  "next_cursor": null
}
```

`total` is the number of rows in the page. When the page is full,
`next_cursor` is the `id` of the last row. Otherwise it is `null`. To read the
next (older) page, give it as `cursor`.

**Errors:**

| Status | Code | Condition |
|---|---|---|
| `400` | `invalid_pagination` | `limit` is outside `1..=200` |
| `400` | `invalid_request` | `since` or `until` is not an RFC 3339 time |
| `403` | `tenant_access_denied` / `insufficient_permissions` / `admin_required` | Caller is not an admin of the tenant, or not a platform admin for `GET /v1/audit` |

## Workflow Packages

A workflow package is a `.cloacina` archive. A client uploads it to a tenant as multipart form data.

### POST /v1/tenants/{tenant_id}/workflows

Upload a workflow package. This route needs `packages.publish` in the tenant (role `write` or `admin`).

**Content-Type:** `multipart/form-data`

**Form fields:**

| Field | Type | Description |
|---|---|---|
| `file` | binary | The `.cloacina` package archive |
| `signature` | text, optional | The detached signature of the archive: the JSON text of the `.sig` file that `cloacinactl package pack --sign` writes. Needed when the server runs with `--require-signatures`; checked whenever it is sent |

The server reads the fields by name, in either order. The `signature` field is
at most 16 KiB. Its JSON:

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
does not cover `signed_at`, and the server does not keep it. See
[Signature verification](#signature-verification) for the check.

**Example (curl):**

```bash
curl -X POST http://localhost:8080/v1/tenants/tenant_acme/workflows \
  -H "Authorization: Bearer clk_a1b2c3d4..." \
  -F "file=@my_workflow.cloacina"
```

With a signature:

```bash
curl -X POST http://localhost:8080/v1/tenants/tenant_acme/workflows \
  -H "Authorization: Bearer clk_a1b2c3d4..." \
  -F "file=@my_workflow.cloacina" \
  -F "signature=<my_workflow.cloacina.sig"
```

**Response:** `201 Created`

```json
{
  "package_id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
  "tenant_id": "tenant_acme",
  "priority_limit": 5
}
```

`priority_limit` is the highest priority that the runs of the package can get:
the limit of the publisher now (CLOACINA-T-1123). A workflow or a task that
declares a higher priority runs at this one. `priority_notice` is present when
the limit is below the highest priority. It is one sentence that gives the
limit and the reason. `cloacinactl` prints it as a warning.

The new version is a **candidate**: it waits for its build. The version in
service stays active and loaded until the build of the new version succeeds.
Then the server swaps the two in one transaction. If the build fails, the old
version stays in service.

An upload of the same bytes returns the same `package_id`. You can upload a
version number one time for each package. See
[Package versions](#package-versions).

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "no 'file' field in multipart request"}` | Missing file field |
| `400` | `{"error": "empty package file"}` | Zero-byte file |
| `400` | `{"error": "…", "code": "malformed_signature"}` | The `signature` field is not a detached signature, is larger than 16 KiB, or names a version or an algorithm the server does not know |
| `403` | `{"error": "…", "code": "signature_required"}` | No `signature` field, and the server requires signed packages |
| `403` | `{"error": "…", "code": "package_tampered"}` | The signature was made for other bytes |
| `403` | `{"error": "…", "code": "untrusted_signer"}` | The signer's key is known neither to the tenant nor to the server-wide org |
| `403` | `{"error": "…", "code": "signer_revoked"}` | The signer's key is revoked |
| `403` | `{"error": "…", "code": "invalid_signature"}` | The signature does not verify with the trusted key |
| `403` | `{"error": "…", "code": "signature_verification_error"}` | Another verification failure, for example a failed key lookup |
| `400` | `{"error": "<detail>", "code": "upload_failed"}` | Package validation or registration failure. This includes a Python package that the server's Python cannot run: `requires_python` excludes it, or the dependencies are vendored for another Python `major.minor` |
| `400` | `{"error": "package '<name>' declares dependencies in pyproject.toml (…) and has no requirements.lock and no vendor/ folder. Run 'cloacinactl package build' …", "code": "python_dependencies_not_locked"}` | A Python package with dependencies and no `vendor/` folder has no `requirements.lock`, or its lock file fails the compiler's checks (an option line, a URL or a path, a pin with no `--hash`, a dependency not pinned; the error names the line). The checks of `cloacinactl package validate` and the compiler. Nothing is stored and no build is queued |
| `413` | `{"error": "package too large: the upload is <N> bytes (<M> MiB), and the limit of this server is <L> bytes (<K> MiB). …", "code": "package_too_large"}` | The upload is larger than `--max-package-bytes` (`CLOACINA_MAX_PACKAGE_BYTES`, default 100 MiB) |
| `500` | `{"error": "internal registry error"}` | Registry initialization failure |

### GET /v1/tenants/{tenant_id}/workflows

List all registered workflows of a tenant. The workflow read routes need
`workflows.read` in the tenant (role `read`, `write` or `admin`).

**Response:** `200 OK`: the `{tenant_id, items, total}` envelope. `total` is
the number of items in the page, not the number of rows in the table.

```json
{
  "tenant_id": "tenant_acme",
  "items": [
    {
      "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
      "package_name": "etl_pipeline",
      "workflow_name": "etl_pipeline",
      "version": "1.2.0",
      "description": "Extract, transform, and load data",
      "tasks": ["extract", "transform", "load"],
      "created_at": "2026-04-01T10:00:00+00:00",
      "paused": false,
      "uploaded_by": "oidc:https://idp.example:sub-123"
    }
  ],
  "total": 1
}
```

`uploaded_by` is the person or the key that uploaded the package: the login
identity, or the name of the API key. The server reads it from the
[audit record](#audit). It is `null` for a package from before the audit
record. The workflow detail response has the same field.

### GET /v1/tenants/{tenant_id}/workflows/{name}

Get the details of one workflow, by package name.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `name` | string | Workflow package name |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
  "package_name": "etl_pipeline",
  "workflow_name": "etl_pipeline",
  "version": "1.2.0",
  "description": "Extract, transform, and load data",
  "tasks": ["extract", "transform", "load"],
  "created_at": "2026-04-01T10:00:00+00:00",
  "build_status": "success",
  "build_error": null,
  "paused": false,
  "declared_params": [
    {
      "name": "source_url",
      "schema": {"type": "string"},
      "required": true
    }
  ],
  "task_graph": []
}
```

| Field | Type | Description |
|---|---|---|
| `workflow_name` | string | Executable workflow name (the identifier to execute by). Differs from `package_name` under the standard convention (package `demo-slow-rust` → workflow `demo_slow_workflow`); falls back to `package_name` for packages predating workflow-name persistence. |
| `build_status` | string | Real build state: `pending` / `building` / `failed` / `success`. |
| `build_error` | string \| null | Build failure detail when `build_status` is `failed`. A package the compiler could not describe during its build is `failed`, with the reason here. A package the server refuses to load, because its code would run in the server (a stream accumulator on a native provider, a Python stream accumulator, a polling accumulator in a Rust package), is `failed` with the reason here. |
| `describe_error` | string | Present only when the compiler could not write the metadata document of a built package: a package built before the document existed that cannot be described from its stored build. `build_status` stays `success`. |
| `not_loaded_reason` | string | Present only on a server without single trust, for a built package with no metadata document: the server does not load it. It waits for the tenant's compiler to describe the package, or the compiler could not (`describe_error`). |
| `paused` | boolean | Whether this workflow is paused. A paused workflow refuses new executions until resumed. |
| `declared_params` | array | Declared input params (named, JSON-Schema-typed slots) the workflow accepts at execute time. Empty when undeclared; same slot shape as the `/interface` surfaces. The execute endpoint validates the submitted `context` against these. |
| `task_graph` | array | Task dependency graph (nodes + upstream deps) for rendering the DAG. Empty for packages predating task-graph persistence. |
| `plugin_interface_version` | integer | Present for a Rust package whose plugin interface is recorded: the version of the Cloacina plugin interface its build has. The list response carries the same field. |
| `needs_new_build` | object | Present only when the package needs a new publish: it was built for another plugin interface than this release loads, and its one rebuild from kept source did not change that. `{reason, built_for, current}`: the reason with the step to take, the interface it was built for (absent when not known) and the one this release loads. `build_status` stays `success`. The list response carries the same field. |
| `uploaded_by` | string \| null | The login identity or the key name that uploaded the package, from the audit record. |
| `priority` | object | Absent for a package with no build. `{asked, given}`: the workflow priority that the code declares (5 when it declares none), and the priority that its runs get now, held to the limit of the publisher (CLOACINA-T-1123). |
| `priority_notice` | string | Present when `given` is lower than `asked`. It says what is asked, what is given, and why. |

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "workflow 'etl_pipeline' not found"}` |

### GET /v1/packages/needs-new-build

The packages of all tenants that need a new publish, for an upgrade across a
change of the plugin interface. This route needs a platform admin key.

**Response:** `200 OK` — `{items, total}` envelope.

```json
{
  "items": [
    {
      "tenant_id": "acme",
      "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
      "package_name": "etl_pipeline",
      "version": "1.2.0",
      "built_for": 7,
      "current": 8,
      "reason": "built for plugin interface 7; this release loads plugin interface 8. ..."
    }
  ],
  "total": 1
}
```

See [After a release that changes the plugin interface](../../how-to/constructors/consume-a-provider/#after-a-release-that-changes-the-plugin-interface).

### GET /v1/tenants/{tenant_id}/workflows/{name}/source

Return the original source files that the `.cloacina` archive of the package
keeps, **read-only**, for display. The source does not depend on the build
state. Thus it is available during a build and after a failed build. `name` can
be a package name or a package UUID, as on `GET .../workflows/{name}`.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `name` | string | Workflow package name or package UUID |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
  "package_name": "etl_pipeline",
  "workflow_name": "etl_pipeline",
  "version": "1.2.0",
  "files": [
    {
      "path": "package.toml",
      "language": "toml",
      "contents": "[package]\nname = \"etl_pipeline\"\n…"
    },
    {
      "path": "src/lib.rs",
      "language": "rust",
      "contents": "use cloacina::*;\n…"
    }
  ]
}
```

| Field | Type | Description |
|---|---|---|
| `files[].path` | string | Path relative to the package source root, forward slashes (e.g. `src/lib.rs`, `package.toml`). |
| `files[].language` | string \| null | Best-effort language id from the file extension (`rust`, `python`, `toml`, …) for syntax highlighting; `null` when unknown. |
| `files[].contents` | string | UTF-8 file contents. Binary and oversized files are omitted from the list. |

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "workflow 'etl_pipeline' not found"}` |

### POST /v1/tenants/{tenant_id}/workflows/{name}/pause

Pause a workflow. The server then refuses new executions of the workflow
(manual **and** triggered) until a resume. Executions that run now continue.
`name` can be the workflow name or the package name. This route needs
`workflows.operate` (role `write` or `admin`).

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
  "name": "etl_pipeline",
  "status": "paused",
  "paused": true
}
```

`status` is `"paused"` here and `"resumed"` on the resume route. `paused` gives
the state after the call. `GET .../workflows/{name}` has the same `paused`
flag.

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "workflow 'etl_pipeline' not found"}` |

### POST /v1/tenants/{tenant_id}/workflows/{name}/resume

Resume a paused workflow. The server accepts new executions again. The
response has the shape of `/pause`, with `status: "resumed"` and
`paused: false`. This route needs `workflows.operate` (role `write` or
`admin`).

### Package versions

A package keeps each version that a client uploaded. Each row has a build
state (`pending`, `building`, `success`, `failed`, `skipped`) and a
`superseded` flag:

| `superseded` | `build_status` | State | Meaning |
|---|---|---|---|
| `false` | `success` | active | In service. At most one per package. |
| `false` | `pending`, `building` | candidate | Waits for its build. The active version is not touched. |
| `false` | `failed` | failed | The build failed. The active version is not touched. |
| `true` | `success` | superseded | Was active. Can be made active again. |
| `true` | `skipped` | skipped | A newer upload or an activation replaced it before it was built, or while it was building. It is never built or made active again. `build_error` names the version that replaced it. |
| `true` | other | abandoned | A candidate that a newer upload or an activation replaced, after its build failed. |

`build_status` is a string, and a later release can add a value. A client
shows a value that it does not know as it is. An older server left some
superseded rows `pending`. The upgrade changes these rows to `skipped`. Their
reason does not name the newer version.

An execution runs all its tasks on the version that it started with. When an
execution starts, the server pins it to the loaded version whose workflow made
its task rows. With the agent fleet, each task gets that version's artifact,
also after a newer version becomes active. See [Execution Agent Fleet](../../explanation/service/execution-agent-fleet/)
for the limits of this rule.

#### GET /v1/tenants/{tenant_id}/workflows/{name}/versions

List each stored version of the package `name`, newest upload first. This
route needs `workflows.read` (role `read`, `write` or `admin`). If the package
has no versions, the response is `404 workflow_not_found`.

```json
{
  "tenant_id": "tenant_acme",
  "items": [
    {
      "id": "7b0c6c4e-3f0d-4a7e-9b56-0b1f5a7a2c11",
      "package_name": "etl_pipeline",
      "version": "1.3.0",
      "active": false,
      "superseded": false,
      "build_status": "failed",
      "build_error": "error[E0425]: cannot find value `x` in this scope",
      "content_hash": "5f2b…",
      "created_at": "2026-03-02T10:15:00+00:00"
    },
    {
      "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
      "package_name": "etl_pipeline",
      "version": "1.2.0",
      "active": true,
      "superseded": false,
      "build_status": "success",
      "content_hash": "9a41…",
      "created_at": "2026-02-20T08:00:00+00:00",
      "compiled_at": "2026-02-20T08:03:10+00:00"
    }
  ],
  "total": 2
}
```

A version has `describe_error` (a string) when the compiler could not write
its metadata document from its stored build. Otherwise the field is absent.

#### POST /v1/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate

Make an earlier built version the active version. There is no rebuild. The
next reconcile pass puts the stored build back in service. The version that
was active becomes superseded. A candidate that waits for a build becomes
`skipped`. The package keeps its paused flag.

Executions that run now stay on the version that they started with. The call
is idempotent for the active version. This route needs `packages.publish`
(role `write` or `admin`). It has no request body.

```json
{
  "tenant_id": "tenant_acme",
  "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
  "package_name": "etl_pipeline",
  "version": "1.2.0",
  "status": "active"
}
```

| Status | Code | Cause |
|---|---|---|
| `404` | `workflow_version_not_found` | The package has no such version. |
| `409` | `workflow_version_not_built` | The version has no successful build. |

### DELETE /v1/tenants/{tenant_id}/workflows/{name}/{version}

Remove a package version in any build state: its rows and their stored
archives. This route needs `packages.publish` (role `write` or `admin`). A
delete of the active version does not make an earlier version active. Use the
activation route for that.

| Build state of the version | Result |
|---|---|
| `success`, `pending`, `failed` | Removed. `200`, and one `package.delete` audit row. |
| `building` | Refused: `409 package_building`. Nothing is removed. Delete it when the build ends. |
| no such name and version | `404 workflow_not_found`. |

A refused delete and a delete of a missing version write no audit row. A later
upload of the same bytes makes a new package row.

A delete removes, in one transaction, the row of the version and what the
compilers built for it:

- the library for each target and the vendored Python set for each platform (`package_artifacts`)
- the bundled providers (`package_providers`)

After the delete, an agent fetch by a digest of the version finds nothing.

An execution that has not finished (a status other than `Completed`, `Failed`
or `Cancelled`) can be pinned to the version. Then the server refuses the
delete with `409` and removes nothing, because the dispatcher sends the later
tasks of that execution from that version. Let the executions finish, or
cancel them, then delete again.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `name` | string | Workflow package name |
| `version` | string | Semantic version |

**Response:** `200 OK`

```json
{
  "status": "deleted",
  "package_name": "etl_pipeline",
  "version": "1.2.0"
}
```

**Errors:**

| Status | Code | Cause |
|---|---|---|
| `404` | `workflow_not_found` | No package of this name and version. |
| `409` | `package_building` | The compiler is building the package. |
| `409` | `package_in_use` | An execution that has not finished is pinned to the version: `version <version> of package '<name>' is in use: <N> execution(s) that have not finished run on it. …` |

### Named workflow instances

An instance is a stored, named set of params for a workflow, with an optional
cron schedule of its own (CLOACI-T-0894). It means "this workflow, with these
params, on this schedule". The web UI lists the instances on the workflow
detail page. `cloacinactl instance` uses the same routes. Create and delete
need `workflows.operate` (role `write` or `admin`). The reads need
`workflows.read`.

| Endpoint | Purpose |
|---|---|
| `POST /v1/tenants/{tenant_id}/workflows/{name}/instances` | Create an instance. Body: `{"instance_name": "...", "params": {...}, "cron": "0 2 * * *", "timezone": "UTC", "enabled": true, "catchup_policy": "skip", "max_active_runs": 1}` — `params`, `cron`, `timezone`, `enabled`, `catchup_policy` and `max_active_runs` are optional (no `cron` = unscheduled binding). `catchup_policy` is `skip` (default) or `run_all`. `max_active_runs` is the most runs of the schedule active at once, 1 or more; omitted, a `run_all` schedule runs one fire time at a time and a `skip` schedule has no limit. A wrong value, or either option with no `cron`, is a `400` (`invalid_schedule_options`). A `params` entry that binds a secret (`{"$secret": "<stored>"}`) under a name the workflow's package does not declare is a `400` (`secret_not_declared`), and no instance is made. Returns `201` with the instance summary. |
| `GET /v1/tenants/{tenant_id}/workflows/{name}/instances` | List instances (`{items, total}` envelope; `limit`/`offset` paging). |
| `GET /v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}` | One instance's summary. |
| `DELETE /v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}` | Delete the instance (and its schedule). Returns `{"deleted": true, ...}`. |

The create body also takes `priority`: the workflow priority of each fire, 0
(the highest) to 10. The server holds each fire to the limit of the creator at
the time of the fire. It does not refuse a priority above the limit. Without
`priority`, each fire gets the priority that the workflow declares.

The instance summary has `id`, `workflow_name`, `instance_name`, `params`,
`cron_expression`, `timezone`, `catchup_policy`, `max_active_runs` (when the
instance declares one), `enabled`, `paused`, `next_run_at`, `last_run_at`,
`created_at`, `priority` and `priority_notice`.

**Errors:** `400` `invalid_instance_name`, `instance_params_invalid`,
`invalid_cron`, `invalid_schedule_options`, `invalid_priority`,
`secret_not_declared`, `invalid_pagination`; `404 instance_not_found`;
`409 instance_exists`.

### Backfills

A backfill runs a workflow one time for each fire time of a cron expression
from `start` to `end`, oldest first (CLOACINA-T-1020). It has its own limit on
active runs. `cloacinactl backfill` uses the same routes. See
[Load History with a Backfill](../../how-to/service/load-history-with-a-backfill/).

| Endpoint | Role | Purpose |
|---|---|---|
| `POST /v1/tenants/{tenant_id}/workflows/{name}/backfills` | `write` | Create a backfill. Returns `200` with the backfill. |
| `GET /v1/tenants/{tenant_id}/workflows/{name}/backfills` | `read` | The backfills of the workflow, newest first, each with its progress (`{tenant_id, items, total}` envelope; `limit` 1 to 1000, default 100; `offset`). |
| `GET /v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}` | `read` | One backfill with its failed intervals. |
| `POST /v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/cancel` | `write` | Stop the backfill: no new interval gets a run, active runs end on their own. Returns the backfill. Cancelling a cancelled or completed backfill changes nothing. |
| `POST /v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry` | `write` | Create a new backfill from the intervals that are failed in backfill `{id}` at the time of the call. Returns the new backfill. |

**Create request:**

```json
{
  "cron": "0 * * * *",
  "timezone": "UTC",
  "start": "2026-01-01T00:00:00Z",
  "end": "2026-08-18T23:00:00Z",
  "max_active_runs": 8,
  "params": { "region": "eu" }
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `start` | string | yes | Start of the range, RFC 3339. |
| `end` | string | yes | End of the range, RFC 3339. The backfill takes each fire time `F` with `start <= F <= end`. For one interval, `start` and `end` are its fire time. |
| `cron` | string | no | The expression that gives the intervals. Omitted: the expression and timezone of the cron schedule of the workflow, when it has exactly one. |
| `timezone` | string | no | IANA timezone of `cron`. Default `UTC` when `cron` is given. |
| `max_active_runs` | integer | no | The most runs of the backfill active at once, 1 or more. Default 1. |
| `params` | object | no | Parameter values for each run, checked against the declared params of the workflow. |
| `priority` | integer | no | The workflow priority of each run, 0 (the highest) to 10. A value outside the range gets `400 invalid_priority`. |

**Retry request:** `{}` or `{"max_active_runs": 4}`. Without the field the
new backfill takes the limit of backfill `{id}`.

**Backfill (response of create, cancel and retry; item of the list):**

```json
{
  "id": "2f1c0a52-6a0e-4a5b-9d0e-3f3f1f6b7c11",
  "workflow_name": "build_hourly_table",
  "cron_expression": "0 * * * *",
  "timezone": "UTC",
  "start": "2026-01-01T00:00:00+00:00",
  "end": "2026-08-18T23:00:00+00:00",
  "max_active_runs": 8,
  "params": { "region": "eu" },
  "status": "running",
  "progress": {
    "total": 5520,
    "completed": 1190,
    "failed": 2,
    "running": 8,
    "remaining": 4320,
    "last_interval_end": "2026-02-19T23:00:00+00:00",
    "next_interval_end": "2026-02-20T00:00:00+00:00"
  },
  "created_at": "2026-11-26T18:00:00+00:00"
}
```

| Field | Description |
|---|---|
| `status` | `running`, `completed` (each interval got a run and each run ended), `cancelled` or `paused`. |
| `progress.total` | Intervals in the backfill. |
| `progress.completed` | Intervals whose run ended `Completed`. |
| `progress.failed` | Intervals whose run ended `Failed` or `Cancelled`, or could not be started. |
| `progress.running` | Intervals whose run has not ended. |
| `progress.remaining` | Intervals with no run yet. |
| `progress.last_interval_end` | The end of the last interval that got a run. Absent before the first. |
| `progress.next_interval_end` | The end of the next interval to get a run. Absent when none remains. |
| `retry_of` | On a retry: the id of the backfill whose failed intervals it runs. |

The server counts `completed` and `failed` from the run history. It does not
count the runs that the run-history retention job deleted.

**Inspect response:**

```json
{
  "backfill": { "id": "2f1c0a52-6a0e-4a5b-9d0e-3f3f1f6b7c11", "status": "running", "progress": { "total": 5520 } },
  "failed_intervals": [
    {
      "interval_start": "2026-01-03T08:00:00+00:00",
      "interval_end": "2026-01-03T09:00:00+00:00",
      "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
      "status": "Failed"
    }
  ],
  "failed_intervals_truncated": false
}
```

`backfill` is the full backfill object. `failed_intervals` is oldest first and
holds at most 1000 entries. `failed_intervals_truncated` is `true` when the
backfill has more. `status` is `Failed`, `Cancelled` or `NotStarted`.
`NotStarted` means that the server could not start a run, and `execution_id` is
then absent.

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_backfill` | `start` or `end` is not an RFC 3339 timestamp; `end` is before `start`; the range holds no interval or more than 100,000; `max_active_runs` is 0; `cron` is omitted and the workflow does not have exactly one cron schedule. |
| `400` | `invalid_cron` | The cron expression or the timezone is not valid. |
| `400` | `backfill_params_invalid` | `params` is not an object or does not match the declared params of the workflow. |
| `400` | `invalid_priority` | `priority` is outside 0 to 10. |
| `400` | `invalid_pagination` | `limit` is outside 1 to 1000, or `offset` is negative. |
| `400` | `invalid_request` | `{id}` is not a UUID. |
| `404` | `backfill_not_found` | No backfill `{id}` for this workflow in this tenant. |
| `409` | `backfill_has_no_failed_interval` | Retry of a backfill with no failed interval. |

## Executions

### POST /v1/tenants/{tenant_id}/workflows/{name}/execute

Execute a workflow. The server answers at once with the ID of the scheduled
execution. This route needs `workflows.run` (role `write` or `admin`).

**Request:**

```json
{
  "context": {
    "source_url": "s3://bucket/data.csv",
    "batch_size": 1000
  },
  "priority": 2
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `context` | object | no | JSON key-value pairs for the workflow context |
| `priority` | integer | no | The workflow priority that the run asks for, 0 (the highest) to 10 (CLOACINA-T-1045). Without it, the run gets the priority that the workflow declares, or 5. The server does not refuse a priority above the limit of the caller. It gives the run the limit of the caller, and says so in `priority` and `priority_notice`. |

**Response:** `202 Accepted`

```json
{
  "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "workflow_name": "etl_pipeline",
  "tenant_id": "tenant_acme",
  "status": "scheduled",
  "priority": {"asked": 2, "given": 2},
  "priority_notice": null
}
```

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `workflow_input_invalid` | The submitted `context` failed validation against the workflow's `declared_params`. Undeclared workflows accept free-form context and never raise this. |
| `400` | `invalid_interval` | The `context` sets `interval_start` or `interval_end` and they are not two RFC 3339 timestamps with `interval_end` after `interval_start`. A context with neither key is not checked. |
| `400` | `secret_not_declared` | The `context` binds a secret (`{"$secret": "<stored>"}`) under a name the workflow's package does not declare, in the stored metadata document of its active version. A package with no stored document declares nothing. No run is made. |
| `400` | `invalid_priority` | `priority` is outside 0 to 10. |
| `400` | `execution_failed` | The tenant runner refused the execution. The message gives the cause. |
| `404` | `workflow_not_found` | The registry of the tenant has no workflow with this name. The tenant `public` does not have this check. |
| `409` | `workflow_paused` | The workflow is paused. Resume it before you execute it. |

### GET /v1/tenants/{tenant_id}/executions

List the workflow executions of a tenant, with filters and pages. The
execution read routes need `executions.read` (role `read`, `write` or
`admin`).

**Query parameters:**

| Param | Type | Default | Description |
|---|---|---|---|
| `status` | string | (none) | Filter by execution status (e.g., `Pending`, `Running`, `Completed`, `Failed`). |
| `workflow` | string | (none) | Filter by workflow name (exact match). |
| `limit` | integer | `100` | Page size. Min `1`, max `1000`. |
| `offset` | integer | `0` | Page offset. Must be ≥ 0. |

**Errors specific to this endpoint:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_pagination` | `limit` outside `[1, 1000]` or `offset` negative. |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "items": [
    {
      "id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
      "workflow_name": "etl_pipeline",
      "status": "running",
      "started_at": "2026-04-02T14:35:00+00:00",
      "completed_at": null,
      "trigger_origin": "manual",
      "priority": {"asked": 5, "given": 5}
    }
  ],
  "total": 1
}
```

`trigger_origin` is `"manual"` for a run from the execute route, and `null`
for a run from a cron schedule, a trigger or a reactor. `priority` is `null`
for an execution from before priorities.

### GET /v1/tenants/{tenant_id}/executions/{exec_id}

Get execution status.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `exec_id` | UUID | Execution identifier |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "status": "Completed",
  "priority": {"asked": 5, "given": 5}
}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "invalid execution ID"}` | `exec_id` is not a valid UUID |
| `404` | `{"error": "<detail>", "code": "execution_not_found"}` | Execution not found |

### POST /v1/tenants/{tenant_id}/executions/{exec_id}/cancel

Cancel an execution (CLOACINA-T-1166). This route needs `workflows.run`
(role `write` or `admin` in the tenant). It has no request body.

In one transaction, the server changes an execution that is `Pending`,
`Running` or `Paused` to `Cancelled`. It also changes each task of the
execution that has not ended (`NotStarted`, `Ready`, `Running`) to
`Cancelled`:

- A task that waits does not start.
- For a task that runs on an agent, the server stops its wait for the
  result at once. It tells the agent to stop the task. A later report of the agent
  changes nothing.
- A task that runs in the process of the server (a server with no agent
  fleet) runs to its end. Its result changes nothing: the task and the
  execution stay `Cancelled`.

The event log of the execution gets `workflow_cancelled`. If run-finished
notices are on for cancelled executions, the alert webhook gets one.

The server does not change an execution that has ended (`Completed`,
`Failed` or `Cancelled`). The answer is `200`, with `cancelled: false` and the
status of the execution.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `exec_id` | UUID | Execution identifier |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "status": "Cancelled",
  "cancelled": true,
  "tasks_cancelled": 3,
  "agents_told": 1
}
```

| Field | Description |
|---|---|
| `status` | The status of the execution after the call |
| `cancelled` | `true` when this call cancelled the execution; `false` when it had ended |
| `tasks_cancelled` | How many tasks this call changed to `Cancelled` |
| `agents_told` | How many of them ran on an agent that the server told to stop |

The audit record gets `execution.cancel`, with the execution ID as target.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "invalid execution ID"}` | `exec_id` is not a valid UUID |
| `403` | `{"code": "insufficient_role", ...}` | The key cannot run workflows (`read`) |
| `403` | `{"code": "tenant_access_denied", ...}` | The key is of another tenant |
| `404` | `{"code": "execution_not_found", ...}` | No run of this tenant has the id |

### GET /v1/tenants/{tenant_id}/executions/{exec_id}/events

Get the event log of one execution. `task_name` is the local name of the task
of the event. It is `null` for an event of the workflow (for example
`workflow_completed`), or when the server cannot find the task.

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "events": [
    {
      "id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
      "event_type": "task_started",
      "event_data": "{\"task_id\": \"extract\"}",
      "task_name": "extract",
      "created_at": "2026-04-02T14:35:01+00:00",
      "sequence_num": 1
    },
    {
      "id": "b2c3d4e5-f6a7-8901-bcde-f12345678901",
      "event_type": "task_completed",
      "event_data": "{\"task_id\": \"extract\"}",
      "task_name": "extract",
      "created_at": "2026-04-02T14:35:05+00:00",
      "sequence_num": 2
    }
  ]
}
```

**Errors:**

| Status | Body |
|---|---|
| `400` | `{"error": "invalid execution ID"}` |
| `500` | `{"error": "internal error: <operation>; the server log has the detail under this response's x-request-id"}` |

### GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks

List the status row of each task of one execution: the progress of the
execution, task by task. This route needs `executions.read` in the tenant.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `exec_id` | UUID | Execution identifier |

**Response:** `200 OK`: `{tenant_id, execution_id, tasks}`. Each item of
`tasks` has `id`, `task_name`, `status`, `sub_status`, `started_at`,
`completed_at`, `attempt`, `max_attempts`, `created_at`, `updated_at` and
`context_size_bytes`, and the fields below.

`status` is one of `NotStarted`, `Ready`, `Running`, `Completed`, `Failed`,
`Skipped` and `Cancelled`. `Cancelled` means that a client cancelled the
execution before the task ended. The set can grow: a client shows a status
that it does not know as it is.

- `last_error`: the message of the failure of the last attempt.
- `error_details`: the traceback of a failed Python task, or the reason of a skipped or abandoned task. It is `null` when there is none.
- `log_url`: the URL of the logs of the attempt in your log stack. It is `null` unless the server has `--task-log-url-template`. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/).

`attempt_errors` lists the error of each failed attempt of the task, oldest
first. It also does this for a task that failed, then succeeded on a retry.
Each entry has `attempt` (from 1), `message`, `details` (the traceback, at
most 16 KiB, or `null`) and `failed_at` (RFC 3339). It is empty when no
attempt failed. For a failed task, the last entry is the error in
`last_error` and `error_details`.

`wait_reason` says why a task waits while the agent fleet holds it back:
`{"code": "...", "message": "..."}`. It is `null` when the task does not
wait, when it is on an agent or runs, and after it ends. The message names
the tenant, the pool and the numbers. The set of codes can grow. A client
shows a code that it does not know with its message.

| Code | The task waits because |
|---|---|
| `plugin_interface` | no agent of its tenant and pool loads the package's plugin interface version |
| `no_agent` | no agent of its tenant and pool is live |
| `platform` | no agent of its tenant and pool runs on a platform the package is built for |
| `too_large` | it requests more CPU or memory than any agent of its pool holds |
| `no_capacity` | the agents that can run it have no free slot or no room for its requests |
| `agent_refused` | the agent it was sent to refused it: full or shutting down |
| `artifact_fetch` | the agent could not fetch the package artifact |
| `dispatch_retry` | the server could not read the tasks in flight or write the placement |
| `secret_keys` | its run binds a secret, and the agent it was placed on has no one-time key left; the agent adds keys at its next heartbeat |
| `pool_at_max` | its pool is at its `max_agents`, and the autoscaler adds no agent for the work that waits; the message names the pool and the max |
| `tenant_agent_limit` | its tenant is at its agent limit, and the autoscaler adds no agent to the pool `default`; the message names the limit |

The autoscaler writes `pool_at_max` and `tenant_agent_limit` on the waiting
tasks of the pool at each tick where the max stops a scale-up. It clears them
at the first tick where the max does not stop it. While a task has one of these
two codes, a hold of the dispatcher for `no_capacity` or `no_agent` keeps it.
A hold for another code replaces it, and the autoscaler does not write over
that code. Placement clears each code.

**Errors:**

| Status | Body |
|---|---|
| `400` | `{"error": "invalid execution ID"}` |
| `500` | `{"code": "internal_error"}` |

### GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output

The end of the stdout and the stderr of each attempt of a task, as one stream
(CLOACINA-T-1091). The server keeps it for the tasks that ran in a worker
process of an agent, for attempts that succeeded and attempts that failed. It
is available when the attempt has ended. This route needs `executions.read`
in the tenant, as for the execution.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `exec_id` | UUID | Execution identifier |
| `task_id` | UUID | Task execution identifier: the `id` of the task in `GET .../executions/{exec_id}/tasks` |

**Query parameters:**

| Param | Type | Default | Description |
|---|---|---|---|
| `attempt` | integer | all | Only this attempt. |

**Response:** `200 OK`

```json
{
  "tenant_id": "acme",
  "execution_id": "6f1c2b1e-58a0-4d0e-9a53-0c8a2f1f4a10",
  "task_id": "0d9c7a52-4f43-41f0-8a39-5b0a3f6f7f11",
  "attempts": [
    {
      "attempt": 1,
      "output": "loading rows\nTraceback (most recent call last):\n...",
      "total_bytes": 812345,
      "cut": true,
      "recorded_at": "2026-11-27T10:15:02.118+00:00"
    }
  ]
}
```

`attempts` is in attempt order. `output` holds at most
`--task-output-max-bytes` of the server (256 KiB by default). When `cut` is
`true`, the server dropped the start, and `total_bytes` gives how much the
attempt wrote. When the agent masks the secrets of the attempt, their exact
values are `***`.

The list is empty for a task whose output the server did not keep: an
`inline` task, the in-process executor, or a task of another execution. The
server deletes stored output after `--task-output-retention-days` (30 by
default). Run-history retention also deletes it with its run. See
[The end of a task's output](../../how-to/service/find-a-tasks-logs/#the-end-of-the-output-of-a-task).

**Errors:**

| Status | Body |
|---|---|
| `400` | `{"error": "invalid execution or task ID"}` |

## Triggers

The cron and trigger schedules of a tenant. The read routes need
`triggers.read` (role `read`, `write` or `admin`). Pause, resume and fire need
`triggers.operate` (role `write` or `admin`).

### GET /v1/tenants/{tenant_id}/triggers

List all schedules (cron and trigger) of a tenant, in pages.

**Query parameters:**

| Param | Type | Default | Description |
|---|---|---|---|
| `limit` | integer | `100` | Page size. Min `1`, max `1000`. |
| `offset` | integer | `0` | Page offset. Must be ≥ 0. |

**Errors specific to this endpoint:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_pagination` | `limit` outside `[1, 1000]` or `offset` negative. |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "items": [
    {
      "id": "c3d4e5f6-a7b8-9012-cdef-234567890123",
      "schedule_type": "cron",
      "workflow_name": "etl_pipeline",
      "enabled": true,
      "cron_expression": "0 2 * * *",
      "trigger_name": null,
      "poll_interval_ms": null,
      "next_run_at": "2026-04-03T02:00:00+00:00",
      "last_run_at": "2026-04-02T02:00:00+00:00",
      "created_at": "2026-03-01T10:00:00+00:00",
      "paused": false,
      "paused_at": null,
      "last_poll_at": null,
      "last_poll_error": null
    },
    {
      "id": "d4e5f6a7-b8c9-0123-def0-345678901234",
      "schedule_type": "trigger",
      "workflow_name": "inbox_processor",
      "enabled": true,
      "cron_expression": null,
      "trigger_name": "check_inbox",
      "poll_interval_ms": 5000,
      "next_run_at": null,
      "last_run_at": "2026-04-02T14:30:00+00:00",
      "created_at": "2026-03-15T12:00:00+00:00",
      "paused": false,
      "paused_at": null,
      "last_poll_at": "2026-04-02T14:30:57+00:00",
      "last_poll_error": null
    }
  ],
  "total": 2
}
```

`last_poll_at` is the time of the last evaluation of a `trigger` schedule by
the scheduler. It is `null` for a cron schedule and for a trigger with no poll
yet. The next poll is due `poll_interval_ms` after it. The Triggers page of
the web UI shows the poll rate from this field.

`last_poll_error` says why the last poll of a trigger gave no answer
(CLOACINA-T-1077). The causes are: no agent of the tenant could take it, no
answer came in time, the agent refused it, or the trigger returned an error.
Nothing fired for that poll. It is `null` after a poll that answered fire or
skip, and on cron rows. The trigger detail
(`GET /v1/tenants/{tenant_id}/triggers/{name}`) has it in `schedule`.

### GET /v1/tenants/{tenant_id}/triggers/{name}

Get the details of a trigger and its recent executions. `name` can be the trigger name or the workflow name.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `name` | string | Trigger name or workflow name |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "schedule": {
    "id": "c3d4e5f6-a7b8-9012-cdef-234567890123",
    "schedule_type": "cron",
    "workflow_name": "etl_pipeline",
    "enabled": true,
    "cron_expression": "0 2 * * *",
    "trigger_name": null,
    "poll_interval_ms": null,
    "paused": false,
    "paused_at": null
  },
  "recent_executions": [
    {
      "id": "e5f6a7b8-c9d0-1234-ef01-456789012345",
      "scheduled_time": "2026-04-02T02:00:00+00:00",
      "started_at": "2026-04-02T02:00:01+00:00",
      "completed_at": "2026-04-02T02:05:30+00:00"
    }
  ]
}
```

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "trigger 'my_trigger' not found"}` |

### POST /v1/tenants/{tenant_id}/triggers/{name}/fire

Fire a trigger by hand. The fire **starts each workflow that the trigger
drives, one time each**: the workflow that its `on = ..` schedule names, and
each workflow that subscribes to it with `#[workflow(triggers = [..])]`. Thus
one operator action replaces a manual run of each workflow.

The server checks the optional `event` against the declared pass-through
schema of the trigger (see `/interface` below). Then it merges `event` into the
context of each workflow that it starts, next to the trigger metadata. The
server marks the started executions `manual`. `name` can be the trigger name
or the workflow name.

**Request:**

```json
{
  "event": {
    "symbol": "ABC",
    "price": 12.5
  }
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `event` | any JSON | no | Typed event merged into each fired workflow's context. Omit to fire with just the trigger metadata. |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "trigger": "check_inbox",
  "fired": 2,
  "executions": [
    {"workflow_name": "inbox_processor", "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7"},
    {"workflow_name": "inbox_archiver", "execution_id": "8d0f7780-8536-51ef-a55c-f18gd2g01bf8"}
  ]
}
```

`fired` is the number of workflows that the fire started: the `on = ..`
workflow and the subscribers. `executions` lists each
`(workflow_name, execution_id)`.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"code": "trigger_event_invalid"}` | `event` does not match the declared pass-through schema of the trigger. |
| `404` | `{"code": "trigger_not_found"}` | The trigger drives no workflow: it has no `on = ..` schedule and no `#[workflow(triggers = [..])]` subscriber. |

### GET /v1/tenants/{tenant_id}/triggers/{name}/interface

The declared pass-through schema of the trigger: the union of the declared
params of each workflow that subscribes to this trigger. Empty `slots` means
a trigger with no types (a free-form event). `/fire` checks an event against
the same slots. The web UI makes a typed fire form from them.

**Response:** `200 OK`

```json
{
  "kind": "trigger",
  "name": "check_inbox",
  "slots": [
    {
      "name": "symbol",
      "schema": {"type": "string"},
      "required": false
    }
  ]
}
```

The `slots` have the shape of the [declared input interface](#get-v1healthreactorsaccumulatorsnameinterface)
of the computation-graph routes (`name`, `schema`, `required`, and an
optional `default`).

### POST /v1/tenants/{tenant_id}/triggers/{name}/pause

Pause a schedule. The server finds the schedule by trigger name or workflow
name, as `GET .../triggers/{name}` does. It sets the schedule paused, so the
scheduler does not fire it. This works for `trigger` **and** `cron`
schedules.

Executions that run now continue. Only new executions stop. This route needs
`triggers.operate` (role `write` or `admin`).

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "id": "d4e5f6a7-b8c9-0123-def0-345678901234",
  "name": "check_inbox",
  "status": "paused",
  "paused": true
}
```

`id` is the UUID of the schedule. `name` is the name in the request path.
`paused` gives the state after the call.

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "trigger 'my_trigger' not found"}` |

### POST /v1/tenants/{tenant_id}/triggers/{name}/resume

Resume a paused schedule. The schedule fires again at its normal times. The
scheduler does **not** run the fires that it missed (skip policy). The
response has the shape of `/pause`, with `status: "resumed"` and
`paused: false`. This route needs `triggers.operate` (role `write` or
`admin`).

## Computation Graph Health

The health routes of the computation graphs. Each route needs a key. The
handler takes the tenant from the key. The read routes need `graphs.read`
(role `read`, `write` or `admin`).

### GET /v1/health/accumulators

List the accumulators that the caller can see, with their health **and
freshness**. The authorization policy of each accumulator filters the list.

**Response:** `200 OK` — unified `{items, total}` envelope.

```json
{
  "items": [
    {
      "name": "market_data",
      "reactor": "pricing_reactor",
      "tenant_id": "public",
      "state": "live",
      "last_event_at": "2026-06-21T20:21:41.283+00:00",
      "events_total": 9861,
      "error": null,
      "status": "live"
    }
  ],
  "total": 1
}
```

| Field | Type | Description |
|---|---|---|
| `state` | string | Health label: `starting` / `connecting` / `live` / `socket_only` / `disconnected`. |
| `last_event_at` | string \| null | RFC 3339 wall-clock of the last boundary the accumulator emitted; `null` if it hasn't emitted yet. |
| `events_total` | integer \| null | Monotonic count of boundaries emitted since load. The UI derives an events/min rate from the delta across polls. |
| `error` | string \| null | Degradation detail when the source is unhealthy. |
| `reactor` / `tenant_id` | string \| null | The reactor this accumulator feeds and its owning tenant (self-registered at load). |
| `status` | object/string | Free-form health value, kept for backward compatibility. `state` is the typed form. |
| `buffer_depth` / `buffer_capacity` | integer \| null | The number of buffered entries, and the declared capacity of a bounded kind. `null` for a kind that does not buffer, or for no bound. |
| `operator_injects` | integer | The number of operator injects (REST or WebSocket) since load. |
| `last_operator_inject_at` | string \| null | RFC 3339 time of the last operator inject. |

:::note
The client calculates staleness from the age of `last_event_at`. The web UI
marks a source as degraded when it has not emitted in its freshness window.
:::

### GET /v1/health/graphs

List the loaded computation graphs with their health. `paused` gives the pause state of the reactor of the graph.

**Response:** `200 OK` — unified `{items, total}` envelope (CLOACI-T-0594 / API-03).

```json
{
  "items": [
    {
      "name": "pricing_graph",
      "health": {"state": "running"},
      "accumulators": ["market_data", "risk_params"],
      "paused": false,
      "reactor": "pricing_reactor",
      "reaction_mode": "when_any",
      "input_strategy": "latest",
      "fires": 42,
      "last_fired_at": "2026-08-01T12:00:00Z",
      "topology": {"nodes": [], "edges": []},
      "source_package": null
    }
  ],
  "total": 1
}
```

Only the detail route of one graph sets `source_package`. The list has
`null`.

### GET /v1/health/graphs/{name}

Get the health of one computation graph, in the shape of a list item.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `name` | string | Graph name |

**Response:** `200 OK`

```json
{
  "name": "pricing_graph",
  "health": {"state": "running"},
  "accumulators": ["market_data", "risk_params"],
  "paused": false
}
```

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "graph 'pricing_graph' not found"}` |

### GET /v1/health/reactors

List the loaded reactors that the caller can see. A reactor stands alone: a
graph binds to a reactor, not the other way. Thus a reactor with no bound
graph is in this list, but not in `GET /v1/health/graphs`. The tenant check is
the same as for graphs.

**Response:** `200 OK` — unified `{items, total}` envelope.

```json
{
  "items": [
    {
      "name": "pricing_reactor",
      "health": {"state": "running"},
      "accumulators": ["market_data", "risk_params"],
      "bound_graphs": ["pricing_graph"],
      "paused": false,
      "fires": 9861,
      "last_fired_at": "2026-06-21T20:21:51.300+00:00",
      "reaction_mode": "when_any",
      "input_strategy": "latest"
    }
  ],
  "total": 1
}
```

| Field | Type | Description |
|---|---|---|
| `accumulators` | array | Accumulators this reactor consumes (its inputs). |
| `bound_graphs` | array | Graphs bound to this reactor; empty when the reactor has no graph yet. |
| `paused` | boolean | Pause state of the reactor. |
| `fires` | integer | Total fires since load (the reactor's live fire counter). |
| `last_fired_at` | string \| null | RFC 3339 timestamp of the last fire; `null` if it hasn't fired yet. |
| `reaction_mode` | string \| null | Firing criteria: `when_any` / `when_all`. |
| `input_strategy` | string \| null | Input strategy: `latest` / `sequential`. |

### GET /v1/health/reactors/{name}/fires

The recent fires of a reactor, newest first. Each fire shows what fired,
whether it completed, its duration, and why it failed.

**Query parameters:** `limit` (optional, default `50`). A value above `200` gives `200`.

**Response:** `200 OK`

```json
{
  "items": [
    { "fired_at": "2026-06-21T20:21:51.300+00:00", "ok": true,  "error": null, "duration_ms": 1, "inputs": {}, "outputs": [], "manual": false },
    { "fired_at": "2026-06-21T20:21:49.297+00:00", "ok": false, "error": "node 'evaluate' failed: …", "duration_ms": 4, "inputs": {}, "outputs": [], "manual": true }
  ],
  "total": 2
}
```

`inputs` maps each source name to the boundary value that caused the fire.
`outputs` holds the terminal outputs of the graph as JSON. It is empty for a
failed fire, and when the executor cannot serialize them (for example a
Python reactor). `manual` is `true` for a `force_fire` or `fire_with` of an
operator.

### GET /v1/health/reactors/{name}/fires/timeseries

The number of fires in each minute of the last 60 minutes, oldest first. A
minute with no fire has `0`. The last entry is the current minute. The fire
heatmap of the web UI uses this route.

**Response:** `200 OK`

```json
{ "buckets": [0, 0, 0, 2870, 6906, 26] }
```

The two fires routes use the same tenant check as `GET /v1/health/graphs`.

### POST /v1/health/reactors/{name}/fire

Fire a reactor by hand. `force_fire` fires with the current cache of the
reactor. `fire_with` first injects the typed `inputs` of each source, then
fires. This route needs `reactors.operate` (role `write` or `admin`).

**Request body:**

```json
{ "mode": "fire_with", "inputs": { "orderbook": { "best_bid": 100.1, "best_ask": 100.4 } } }
```

The default `mode` is `force_fire`, which ignores `inputs`. The server checks
each value in `inputs` against the declared slot schema of its source (see
`/interface` below). Then it encodes the value to the wire format of the
boundary. The server refuses a `mode` that it does not know.

**Errors:** `400` `reactor_input_invalid`, `empty_inputs` (`fire_with` with no
`inputs`), `invalid_input`; `403 reactor_op_denied`; `404 reactor_not_found`.

**Response:** `200 OK`

```json
{ "reactor": "orderbook_rx", "mode": "fire_with", "sources_injected": ["orderbook"] }
```

`mode` in the answer is a string: `force_fire` or `fire_with` in this
release. A client reads a value that it does not know with no failure. The
Rust type `FireModeInfo` reads it as `Unknown`.

### POST /v1/health/accumulators/{name}/inject

Push one typed event into a running accumulator. This is the REST form of the
accumulator WebSocket push. This route needs `accumulators.inject` (role
`write` or `admin`).

**Request body:** `{ "event": { "best_bid": 100.1, "best_ask": 100.4 } }`

**Errors:** `400` `accumulator_input_invalid`, `invalid_input`;
`403 accumulator_access_denied`; `404 accumulator_not_found`.

### GET /v1/health/{reactors|accumulators}/{name}/interface

The declared input interface: the typed slots that an operator gives to
`fire_with` or `inject`. The slot schema comes from the boundary type **when
the type derives `schemars::JsonSchema`**. Otherwise `schema` is the empty
schema `{}`, which accepts any value. The web UI shows the slots as typed
forms.

**Response:** `200 OK`

```json
{
  "kind": "accumulator",
  "name": "orderbook",
  "slots": [
    { "name": "orderbook", "schema": { "type": "object", "properties": { "best_bid": {"type":"number"}, "best_ask": {"type":"number"} } }, "required": false }
  ]
}
```

## Tenant agent fleet

These routes manage the **agent limit** of a tenant and the **scale of its
fleet**. They set a `desired_count`: the target that the
[fleet actuator](../../explanation/service/execution-agent-fleet/#pluggable-actuators--substrate-guard)
and the autoscaler reconcile to. They do **not** start containers.

The authorization table of the server controls each route:

- To **read** the limit or the fleet view of a tenant, a key needs
  `limits.read` or `fleet.read` in the tenant (role `read`, `write` or
  `admin`). A key of another tenant gets `403 tenant_access_denied`. A
  platform admin key can read each tenant.
- To **provision or deprovision**, a key needs `fleet.scale` in the tenant
  (role `admin`). A platform admin key can do this for each tenant.
- To **set or clear** the limit of a tenant, a key must be a platform admin
  key. A tenant cannot increase its own limit (NFR-004).

### GET /v1/tenants/{tenant_id}/limits

The effective agent limit of the tenant. This route needs `limits.read` in the tenant.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "default_max_agents": 4,
  "tenant_override": 6,
  "effective_limit": 6
}
```

| Field | Type | Description |
|---|---|---|
| `default_max_agents` | integer | Platform-wide default (`CLOACINA_DEFAULT_MAX_AGENTS`). |
| `tenant_override` | integer \| null | Per-tenant exception if an admin set one; `null` when none. |
| `effective_limit` | integer | The limit actually enforced: `tenant_override` if set, else `default_max_agents`. |

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `401` | (auth) | Missing or invalid API key. |
| `403` | `tenant_access_denied` | The key is not a key of `tenant_id`, and it is not a platform admin key. |
| `500` | `internal_error` | Failed to read the limit. |

### POST /v1/tenants/{tenant_id}/limits

Set or replace the agent limit exception of a tenant. This route needs a platform admin key.

**Request:**

```json
{ "max_agents": 6 }
```

| Field | Type | Required | Description |
|---|---|---|---|
| `max_agents` | integer | yes | The new per-tenant ceiling. Becomes `tenant_override`. |

**Response:** `200 OK` — the resulting `TenantAgentLimitInfo` (same shape as `GET`).

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `401` | (auth) | Missing or invalid API key. |
| `403` | `admin_required` | The caller is not a platform admin key. |
| `500` | `internal_error` | Failed to set the limit. |

### DELETE /v1/tenants/{tenant_id}/limits

Remove the exception of a tenant. The tenant then has the platform default.
This route needs a platform admin key.

**Response:** `200 OK` — the resulting `TenantAgentLimitInfo`, now with
`tenant_override: null` and `effective_limit` equal to `default_max_agents`.

**Errors:** same as `POST .../limits`.

### Agent pools

The managed agents of a tenant are in pools. See
[Agent pools](../../explanation/service/execution-agent-fleet/#agent-pools).
Each tenant has the pool `default`. The limits and fleet routes of this
section are for `default`. A task that names a pool runs only on the agents of
that pool. A task with no pool runs on `default`
([How a task is placed](../../explanation/service/execution-agent-fleet/#how-a-task-is-placed)).

The `cpu_limit` and `memory_limit` of a pool give the size of one of its
agents. If the pool sets no limit, its requests give the size. This size is
the total that the agent reports, and the most that a task of the pool can
request.

#### GET /v1/tenants/{tenant_id}/pools

The pools of the tenant, `default` first. This route needs `pools.read` in the tenant.

**Response:** `200 OK`

```json
{
  "items": [
    {
      "tenant_id": "tenant_acme",
      "pool": "default",
      "settings": {},
      "desired_agents": 2,
      "live_agents": 2
    },
    {
      "tenant_id": "tenant_acme",
      "pool": "big",
      "settings": { "memory_limit": "32Gi", "max_concurrency": 1, "max_agents": 1 },
      "desired_agents": 1,
      "live_agents": 1
    }
  ],
  "total": 2
}
```

| Field | Type | Description |
|---|---|---|
| `pool` | string | Pool name. |
| `settings` | object | The pool's settings as stored (see `PUT`). A field that is absent means the server-wide default. |
| `desired_agents` | integer | How many agents the server keeps for the pool now: the tenant's `desired_count` for `default`; for another pool the count the autoscaler set, within its `min_agents` and `max_agents` (with no `min_agents`, its `max_agents`). |
| `live_agents` | integer | Agents of the pool that are registered and alive now. |

**Errors:** `401`; `403 tenant_access_denied`; `500`.

#### GET /v1/tenants/{tenant_id}/pools/{pool}

One pool, in the shape of a list item. This route needs `pools.read` in the tenant.

**Errors:** `401`; `403 tenant_access_denied`; `404 pool_not_found`; `500`.

#### PUT /v1/tenants/{tenant_id}/pools/{pool}

Create a pool, or replace all its settings. This route needs a platform admin
key. The pool name has lowercase letters, digits and `-`, 40 characters at
most.

**Request:** every field is optional.

```json
{
  "cpu_request": "2",
  "memory_request": "16Gi",
  "cpu_limit": "8",
  "memory_limit": "32Gi",
  "max_concurrency": 1,
  "image": "registry.example/cloacina-agent:1.2.3",
  "service_account_name": "team-data",
  "service_account_annotations": {
    "eks.amazonaws.com/role-arn": "arn:aws:iam::000000000000:role/example-team"
  },
  "extra_egress": [
    { "cidr": "198.51.100.0/24", "ports": [{ "port": 443, "protocol": "TCP" }] }
  ],
  "max_agents": 1
}
```

| Field | Type | Description |
|---|---|---|
| `cpu_request`, `memory_request`, `cpu_limit`, `memory_limit` | string | Kubernetes quantities for the agent container (`500m`, `32Gi`). A request must not be above its limit; the one that is not set counts with its server-wide default. |
| `max_concurrency` | integer | Tasks one agent runs at the same time, 1 to 1024. Absent: the agent's default, 4. |
| `image` | string | Agent image. Absent: the server-wide `CLOACINA_AGENT_IMAGE`. |
| `service_account_name` | string | Kubernetes ServiceAccount the pool's pods run as. The actuator creates it in the tenant namespace. |
| `service_account_annotations` | object | Annotations for that ServiceAccount (a cloud workload identity). Needs `service_account_name`. Two pools of a tenant that name one ServiceAccount must give the same annotations. |
| `pod_labels` | object | Labels added to the pool's pods. Keys and values must be valid Kubernetes label keys and values. The keys the actuator sets itself (`app.kubernetes.io/name`, `cloacina.managed`, `cloacina.tenant`, `cloacina.pool`) are refused. 32 at most. |
| `pod_annotations` | object | Annotations added to the pool's pods. Keys must be valid annotation keys. 32 at most. |
| `automount_service_account_token` | boolean | The pod's `automountServiceAccountToken`. Absent: left out of the pod, the cluster default applies. |
| `extra_egress` | array | Egress rules added to the default (DNS and the server only). Each has `cidr` (IPv4 or IPv6 block, no host bits set) and optional `ports` (`port` 1 to 65535; `protocol` `TCP` (default), `UDP` or `SCTP`). No ports: every port. 64 rules at most. |
| `max_agents` | integer | For a pool other than `default`: the most agents the pool runs (needed; 0 to 1000). Refused for `default`, whose max is the tenant's agent limit. |
| `min_agents` | integer | For a pool other than `default`: the fewest agents, at most `max_agents`. The pool scales between the two on its waiting work and goes back to this count when idle; `0` lets it scale to zero. Absent: the pool keeps `max_agents` agents. Refused for `default`. |

**Response:** `200 OK`: the pool, in the shape of a list item. The actuator
applies the settings at its next tick. A changed setting replaces the agents
of the pool one by one.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_pool_settings` | The body is not the JSON object above (for example an unknown field, at any level), or a value is not valid: a malformed quantity, a request above its limit, a bad pool or ServiceAccount name, a bad label or annotation key, a label key the actuator sets itself, a bad CIDR block, port or protocol, an agent count that is missing or not allowed, a `min_agents` above `max_agents`. The message names the field. |
| `401` | (auth) | Missing or invalid API key. |
| `403` | `admin_required` | The caller is not a platform admin key. |
| `500` | `internal_error` | Failed to store the pool. |

The request refuses an unknown field. The answers of the pool routes do not.
A client reads an answer from a newer server with a field that it does not
know, and ignores that field.

#### DELETE /v1/tenants/{tenant_id}/pools/{pool}

Remove a pool. This route needs a platform admin key. The server refuses while
the pool has agents: its `max_agents` must be 0, and no agent of the pool may
be alive. Then the server deletes the Deployment and the NetworkPolicy of the
pool, and removes the pool. The ServiceAccount of the pool stays. For
`default`, the call clears the settings of the pool, and the pool stays.

**Response:** `204 No Content`

**Errors:** `401`; `403 admin_required`; `404 pool_not_found`;
`409 pool_has_agents`; `500`.

### GET /v1/tenants/{tenant_id}/fleet

The fleet view of the tenant. This route needs `fleet.read` in the tenant.

**Response:** `200 OK`

```json
{
  "tenant_id": "tenant_acme",
  "desired_count": 2,
  "actual_count": 2,
  "effective_limit": 6,
  "default_max_agents": 4
}
```

| Field | Type | Description |
|---|---|---|
| `desired_count` | integer | The agent count that the tenant asks for: the target of the actuator and the autoscaler. |
| `actual_count` | integer | The live agents of the tenant (a heartbeat in the recent past), from the roster in the database. This is the count of the whole fleet, on all server replicas. |
| `effective_limit` | integer | The hard limit of provisioning: the exception if it is set, else the default. |
| `default_max_agents` | integer | Platform-wide default. |

**Errors:** same shape as `GET .../limits` (`401` / `403 tenant_access_denied` / `500`).

### POST /v1/tenants/{tenant_id}/fleet/provision

Ask for one more agent. This route needs `fleet.scale` in the tenant (role
`admin`). It adds 1 to `desired_count` while the count is below the effective
limit.

**Response:** `200 OK`: the updated `FleetScaleInfo`.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `401` | (auth) | Missing or invalid API key. |
| `403` | `tenant_access_denied` / `insufficient_permissions` | The key is not a key of `tenant_id`, or it is a key of the tenant without the `admin` role. A platform admin key passes the two checks. |
| `409` | `at_capacity` | `desired_count` is at the effective limit. Ask a platform admin to increase the limit, or deprovision first. |
| `500` | `internal_error` | Failed to store the new desired count. |

### POST /v1/tenants/{tenant_id}/fleet/deprovision

Release one agent. This route needs `fleet.scale` in the tenant (role
`admin`). It subtracts 1 from `desired_count`, to a minimum of 0. A
deprovision at 0 changes nothing and is not an error.

**Response:** `200 OK`: the updated `FleetScaleInfo`.

**Errors:** `401`; `403` (`tenant_access_denied` for a key of another tenant,
or `insufficient_permissions` for a key of the tenant that is not `admin`);
`500`. There is no `409`.

:::note
`POST /v1/tenants` sets the `desired_count` of the new tenant to
`min(CLOACINA_INITIAL_AGENTS, CLOACINA_DEFAULT_MAX_AGENTS)`. The defaults give
`min(1, 4) = 1`. `0` turns this off. If this step fails, the server logs a
warning and still creates the tenant. Thus the first `GET .../fleet` of a new
tenant usually shows `desired_count: 1`.
:::

## Execution-Agent Fleet

When the server runs an agent fleet, the agents call these routes to register,
send heartbeats and return results. Agents use them, not usual API clients.
For the limit and provision routes that set how many agents a tenant runs, see
[Tenant agent fleet](#tenant-agent-fleet).

| Method | Path | Purpose |
|--------|------|---------|
| `POST` | `/v1/agent/register` | An agent announces itself and its advertised heartbeat interval (plus a pool of one-time ephemeral secret keys). |
| `POST` | `/v1/agent/heartbeat` | Liveness heartbeat; missing heartbeats let the sweeper evict the agent and reassign its in-flight work. The answer's `replenish_keys` is how many one-time keys the agent's pool lacks, the same on every replica. |
| `POST` | `/v1/agent/keys` | An agent replenishes its one-time ephemeral secret-key pool (used for HPKE-wrapped secret delivery, CLOACI-T-0861). The pool is one table that every replica reads. |
| `POST` | `/v1/agent/result` | An agent returns the outcome of a dispatched unit of work. |
| `POST` | `/v1/agent/undecodable` | An agent says that it cannot decode a pushed work packet, by the packet's delivery row id. The dispatch of that packet fails at once. |
| `GET`  | `/v1/agent/artifact/{digest}` | An agent fetches a content-addressed package artifact by digest. The header `x-build-target-triple` names the `<arch>-<os>` target of the build served: the target the package's metadata document records for the primary build (the server's own target for a build that records none), or the target of a per-target build. A package with no library gets no header. |
| `GET`  | `/v1/agent/source/{digest}` | An agent fetches a content-addressed **source** archive by digest (for build-on-agent flows). |
| `GET`  | `/v1/agent/providers/{digest}` | An agent fetches a content-addressed **provider** archive by digest. |
| `GET`  | `/v1/agent/python-vendor/{digest}?platform=<arch>-<os>` | An agent fetches the dependencies the compiler vendored for a Python package and the agent's platform. `200` with the archive, `204` when the package has no set for the platform, `400` without `platform`, `404` for an unknown digest. |

Each of these routes needs `agent.act`. Only a key of role `agent` holds it.
The platform admin flag does not give it, so a platform admin key cannot act
as an agent. The handlers limit the work to the tenant of the caller. Each
`POST` route checks the `protocol_version` of the agent, and answers
`400 protocol_version_mismatch` for a version that the server does not
support.

An agent belongs to the key that registered it. A `POST /v1/agent/register`
with an `agent_id` that another tenant or another key holds gets
`409 agent_id_taken`. With no `agent_id`, the server gives a new one. A key
with no tenant cannot register an agent: `403 agent_no_tenant`.

`heartbeat`, `keys` and `result` answer `404 agent_not_registered` for an agent
ID that is not registered. They answer `403 agent_access_denied` for an agent
that another key holds. A result changes the task state only when it comes
from the agent of the work packet, with the `dispatch_id` of the packet. See
[who may act as an agent](../../explanation/service/execution-agent-fleet/#who-may-act-as-an-agent).

`POST /v1/agent/undecodable` takes `agent_id`, `push_id` (the `id` of the
push frame), `error` and an optional `agent_version`. The agent check is the
same as for `result`. The row must be for that agent in its tenant:

- A row of another recipient or tenant gets `404 delivery_row_not_found`.
- An unknown `push_id` gets `404 delivery_row_not_found`.
- A row that holds no work packet gets `400 not_a_work_packet`.

None of these answers changes state. See
[a packet the agent cannot decode](../../explanation/service/execution-agent-fleet/#a-packet-the-agent-cannot-decode).

See [Execution-Agent Fleet](../../explanation/service/execution-agent-fleet/)
for how the fleet works, and [Deploy an Execution-Agent Fleet](../../how-to/service/deploy-an-execution-agent-fleet/) to run one.

## Admin & Operations

Read routes for operators, to watch the fleet and the builds. They are
different from the `/v1/agent/*` routes above, which agents use.

### GET /v1/agents

The agent roster: the live agents of the fleet, with the capacity that each
one reports and its liveness. This route needs `agents.read`: the role
`admin`, or a platform admin key. The handler gives an `admin` key of a
tenant only the agents of its own tenant. A platform admin key gets the agents
of all tenants.

**Response:** `200 OK`: the `{items, total}` envelope of agents.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `403` | `insufficient_permissions` | The role of the caller is not `admin`. |

### GET /v1/compiler/status

The build status from the compiler (queue depth, recent build results). This
route needs a platform admin key.

**Response:** `200 OK`: the build status of the compiler.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `403` | `admin_required` | The caller is not a platform admin key. |

## WebSocket Endpoints

The server also has WebSocket endpoints for computation graphs and event delivery:

- **`/v1/ws/accumulator/{name}`**: push events into an accumulator. Needs `accumulators.inject`.
- **`/v1/ws/reactor/{name}`**: send commands (fire, pause, resume) to a reactor and read its state. Needs `graphs.read` to connect.
- **`/v1/ws/delivery/{recipient}`**: subscribe to the outbox deliveries, at least once. `cloacinactl execution events --follow` and the SDK subscribers get execution events through it.

A WebSocket connection authenticates with a Bearer API key, or with a
single-use ticket from `POST /v1/auth/ws-ticket` in `?token=`. See
[WebSocket Protocol](../websocket-protocol/) for the connection and the
message formats.

## Unmatched routes

A path that matches no route gets a JSON `404`:

```json
{"error": "no route matches this request", "code": "not_found"}
```

When the server includes the embedded web UI, a path outside the API prefixes
gets the UI instead.

## Operational Caveats

These are failure modes and rules of the server that are not easy to see.
Know them before you deploy `cloacina-server`.

### Authentication cache

- The key cache is an LRU cache with **256 entries and a 30-second time to
  live**. A change to a key (rare) shows only after the time to live.
- These operations send a revocation notice: a key revoke
  (`DELETE /v1/auth/keys/{id}`, `DELETE /v1/tenants/{tenant_id}/keys/{key_id}`),
  a logout, a refresh and a tenant delete. When the notice arrives, each
  replica clears its **full** cache, not only the revoked key.
- Thus a revocation applies on each replica at once. The next requests fill
  the cache again, so the database gets more key queries for a short time.
- A replica whose notice listener is down refuses the key within the
  30-second time to live.

### WebSocket tickets

- A ticket from `POST /v1/auth/ws-ticket` is **single use**, with a 60-second
  time to live. If a client gets a ticket and does not upgrade, the ticket
  expires. A retry needs a new ticket.
- The server stores tickets in its database, so a ticket works on each server
  replica. At each issue, the server deletes the expired tickets.

### Tenant database isolation

- **A runner for each tenant.** Each tenant has its own `DefaultRunner`, with
  its own scheduler loop, executor pool and database pool. `TenantRunnerCache`
  holds it from the server start until the tenant delete. A workflow
  execution writes to the schema of the tenant, not to `public`.
- **Triggers for each tenant.** `GET /v1/tenants/{tenant_id}/triggers` uses
  the `Database` of the tenant from `TenantDatabaseCache`. Thus its SQL reads
  the `schedules` table of the tenant, not a shared table.
- **Cache eviction at a tenant delete.** `DELETE /v1/tenants/{schema_name}`
  evicts the tenant from `TenantRunnerCache` and `TenantDatabaseCache` as
  steps of its teardown. You do not need to restart the server.
- **`SET search_path` fails closed.** A connection of a tenant sets
  `search_path` to the schema of the tenant only. If `SET search_path` fails,
  the connection fails. It does not fall back to `public`.

### Request handling

- All routes share one body limit: the package upload limit
  (`--max-package-bytes` or `CLOACINA_MAX_PACKAGE_BYTES`, 100 MiB by default)
  plus 64 KiB for the multipart framing. No route has its own limit.
- The server sets **no request timeout**. Use the timeouts of the operating
  system or of a reverse proxy.
- **Database admin operations are synchronous.** A tenant create or delete
  blocks the request handler until it ends. Large schemas or a slow database
  can cause client timeouts. Provisioning has no background path.

### Bootstrap key

- At a start with no live platform admin key in the database (not revoked,
  not expired, `is_admin = true`), the server makes a platform admin key. If
  you give `--bootstrap-key` or `CLOACINA_BOOTSTRAP_KEY`, it uses that value.
- The server writes the plaintext to `~/.cloacina/bootstrap-key` with mode
  `0600`, over an older file. **The server never logs the plaintext.** Read it
  from the file. You cannot get it in another way later.
- While a live platform admin key exists, the server does not make a bootstrap
  key. Tenant keys do not count.
- To rotate the bootstrap key, make a new key with `POST /v1/auth/keys` and
  `"platform_admin": true`, then revoke the old key. The server does not
  revoke the last live platform admin key (`409 last_platform_admin_key`).

### Signature verification

- The signature of a package comes with the upload, as the `signature` field
  of `POST /v1/tenants/{tenant_id}/workflows`. The server does **not** sign
  packages. It only verifies them. The publisher signs with its own private
  key (`cloacinactl package pack --sign`, `package publish --sign`). The
  private key never leaves the publisher.
- If `--require-signatures` (or `CLOACINA_REQUIRE_SIGNATURES=true`) is set, the
  server refuses an upload with no `signature` field with
  `403 signature_required`. Without it, an upload with no signature passes.
  In the two cases, the server checks a signature that the upload sends.
- The server checks the signature against the bytes of the same request. It
  looks for the signer in the [trusted keys](#trusted-keys) of the tenant in
  the path first. Then, if `--verification-org-id` is set, it looks in the
  trusted keys of that verification org. The first list that holds the key as
  a live key decides. With no `--verification-org-id`, each tenant trusts
  only its own keys.
- The answers are:
  - A signer in neither list: `403 untrusted_signer`.
  - A signer that a list holds as revoked, and no list holds as live: `403 signer_revoked`.
  - A signature for other bytes: `403 package_tampered`.
  - A signature that does not verify: `403 invalid_signature`.
  - A field that is not a detached signature: `400 malformed_signature`.
- The server stores the signature of an accepted upload in the schema of the
  tenant, with the org whose key list held the signer. With
  `--require-signatures`, the server verifies each package again when it
  loads the package. A revoke of a key does not unload a loaded package. See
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
  See the `health` field of `GET /v1/health/graphs/{name}` for the state of a
  graph.

## See Also

- [CLI Reference](../cli/): the flags of `cloacinactl server start`, and the bootstrap key.
- [DatabaseAdmin API](../database-admin/): how the server provisions a tenant.
- [Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/): the design of the schema isolation.
- [WebSocket Protocol](../websocket-protocol/): the WebSocket endpoints and message formats.
- [Reconciler Pipeline](../../explanation/service/reconciler-pipeline/): how the server loads and unloads packaged workflows.
