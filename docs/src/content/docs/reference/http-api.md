---
title: "HTTP API Reference"
description: "Complete REST API reference for the Cloacina API server (cloacinactl server start)"
sidebar:
  order: 6
---

The Cloacina API server (`cloacinactl server start`) exposes a REST
API backed by PostgreSQL or SQLite for managing API keys, tenants,
workflows, executions, triggers, and computation-graph health.

All authenticated routes are mounted under the `/v1/` prefix. The
unauthenticated probes `/health`, `/ready`, and `/metrics` are at the
root. The server subcommand was renamed from `cloacinactl serve` to
`cloacinactl server start` in an earlier release; older docs may
still mention the old name.

## Universal response invariants

Every response from every route in this document carries these two
invariants. They are not repeated per-endpoint below.

### Error envelope (`ApiError`)

Every non-2xx response — regardless of endpoint or status code — has
this JSON body:

```json
{
  "error": "human-readable message",
  "code": "machine_readable_code"
}
```

The error-body examples shown later in this document omit the `code`
field for brevity. **In every case the real response body also
includes a stable `code` field** clients can switch on. The full
catalog of codes by route and status, plus client retry guidance,
lives in [API Error Envelope](../api-error-envelope/).

### `500` responses

A `500` body never holds the text of a database error or of another internal
error. It holds a fixed message, for example
`internal error: failed to list tenants; the server log has the detail under this response's x-request-id`,
and the code `internal_error`. The server logs the cause at error level with the
`request_id` of the response's `x-request-id` header.

### Request correlation: `x-request-id`

Every response (successful and error alike) carries an
`x-request-id` response header set by the outermost middleware. The
same ID appears in the server's structured logs as the `request_id`
span field. Capture this header on every non-2xx response — it's the
only identifier that ties a client-observed failure to the server's
logs. If the client supplies an inbound `x-request-id` header the
middleware honours it (enables end-to-end trace propagation).

### Server release: `x-cloacina-version`

Every response carries the header `x-cloacina-version` with the server's
release (`0.14.1`). `cloacinactl` reads it from its first answer and prints one
warning on stderr when its own minor differs; the call goes on. The server
refuses no client by version. The Rust client exposes the value as
`Client::server_version()` and sends `user-agent: cloacina-client/<version>`
(`cloacinactl/<version>` from `cloacinactl`).

### Live event streaming (WebSocket)

Live execution-event streaming is delivered over the WebSocket delivery
substrate, not SSE. The CLI's `execution events --follow` mints a
single-use WebSocket ticket (`POST /v1/auth/ws-ticket`), connects to the
delivery endpoint addressed at `exec_events:<execution_id>`, and tails events
live until interrupted. For a historical snapshot, poll
`GET /v1/tenants/{tenant_id}/executions/{exec_id}/events?since=…`; `--since` and
`--follow` cannot be combined yet (cursor support is future work). See the
[WebSocket Protocol](../websocket-protocol/) for the
envelope and ticket flow.

## Authentication

All endpoints except health checks require a valid API key passed as a Bearer token:

```
Authorization: Bearer clk_a1b2c3d4e5f6...
```

**Key format:** API keys use the `clk_` prefix followed by a cryptographically random string.

**Validation flow:**

1. Extract the `Authorization: Bearer <key>` header
2. Hash the key with SHA-256
3. Check the LRU cache (256 entries, 30-second TTL)
4. On cache miss, validate against the database
5. On success, insert `AuthenticatedKey` into request extensions

**Error responses:**

| Status | Body | Cause |
|---|---|---|
| `401` | `{"error": "missing or malformed Authorization header"}` | No `Authorization` header or not `Bearer` scheme |
| `401` | `{"error": "invalid or revoked API key"}` | Key not found or has been revoked |
| `401` | `{"error": "the API key has expired", "code": "key_expired"}` | The key's `expires_at` has passed |
| `500` | `{"error": "internal error during authentication"}` | Database error during validation |

## Public Endpoints

These endpoints require no authentication.

### GET /health

Liveness check. Always returns 200. `version` is the server's release.

**Response:** `200 OK`

```json
{"status": "ok", "version": "0.14.1"}
```

### GET /ready

Readiness check, for platform health only. Verifies two things: the
database connection pool is healthy, and the embedded Python runtime is
usable. A crashed computation graph does not fail readiness; see
`GET /v1/health/graphs`.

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

The embedded Python interpreter is wedged by a package import that
hung, and only a restart of this process fixes it. `/ready` has no
authentication, so `reason` is one of these two fixed strings and never
names a package. The package is named in the server log, in the
`PYTHON RUNTIME WEDGED` error line.

### GET /metrics

Prometheus metrics endpoint. No authentication.

By default it is on the main listener. When the server runs with
`--metrics-bind <ADDR>` (env `CLOACINA_METRICS_BIND`), `/metrics` is
served only on that address, and the main listener answers
`404 Not Found` for it. The metrics listener serves no other route.

**Response:** `200 OK` with `Content-Type: text/plain; version=0.0.4`

```
# HELP cloacina_up Server is running
# TYPE cloacina_up gauge
cloacina_up 1
```

### GET /openapi.json

Machine-readable OpenAPI contract for the server, generated from the
handlers' utoipa annotations. This is the same document the
`cloacina-server emit-openapi` subcommand (on the **server binary**,
not cloacinactl; needs no database) prints to stdout; a committed copy
lives at `docs/public/openapi.json` and `angreal docs spec-check` gates
drift between them.

**Response:** `200 OK` with `Content-Type: application/json` — the OpenAPI spec.

> **Coverage note:** the spec describes only utoipa-annotated routes.
> Several route families documented on this page are mounted in code
> but not yet annotated, so they are absent from `openapi.json`:
> tenant fleet (`/v1/tenants/{id}/fleet*`), tenant limits
> (`/v1/tenants/{id}/limits`), the agent protocol (`/v1/agent/*`),
> the OIDC login pair (`/v1/auth/oidc/login`, `/v1/auth/callback`),
> and all `/v1/ws/*` endpoints (the WebSocket flows are deliberately
> out of the spec's scope). This page is the superset; the spec is the
> machine-checked subset.

## Login and Sessions

These endpoints establish and manage an interactive login session. The
**login** endpoints are **public** (the caller has no bearer key yet — they
mint one), while the **session-lifecycle** endpoints act on the caller's own
key and require authentication.

| Method | Path | Auth | Purpose |
|--------|------|------|---------|
| `POST` | `/v1/auth/local/login` | Public | Exchange local-account credentials for API key(s). Returns the membership set (one scoped key per tenant the account belongs to). |
| `GET`  | `/v1/auth/oidc/login` | Public | Begin the OIDC authorization-code flow — redirects the browser to the configured identity provider. Only mounted when OIDC is configured (`CLOACINA_OIDC_ISSUER` et al.). |
| `GET`  | `/v1/auth/callback` | Public | OIDC redirect target. Validates the ID token, maps claims to principals via `CLOACINA_OIDC_MAP`, and mints one scoped key per matched tenant. On success it returns the membership set as JSON, or (when `CLOACINA_OIDC_SUCCESS_REDIRECT` is set) redirects to the SPA with the memberships in the URL fragment. |
| `POST` | `/v1/auth/refresh` | Authenticated (any role) | Refresh the caller's own login session. |
| `POST` | `/v1/auth/logout` | Authenticated (any role) | End the caller's own login session. |
| `GET`  | `/v1/auth/whoami` | Authenticated (any role) | Return the caller's own tenant scope and role, so a UI can gate write/admin controls. |

See [Configure OIDC / SSO login](../../how-to/service/configure-oidc-sso/)
for the identity-provider setup and claim-mapping policy.

## Key Management

### POST /v1/auth/keys

Create a new API key. The plaintext key is returned exactly once and cannot be retrieved again. Requires a platform admin key.

Without `platform_admin`, the key belongs to the tenant `public`. With `"platform_admin": true`, the key has no tenant, role `admin` and `is_admin = true`, like the bootstrap key, and no expiry. Use it to rotate the bootstrap key: make a new platform admin key, store it, revoke the old one.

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

> **Naming note:** the request field is `role`; the response field
> is `permissions`. They carry the same value (e.g., `"admin"`).
> The split is a historical artifact and intentional for backward
> compatibility — clients should send `role` in requests and read
> `permissions` from responses.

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
  "expires_at": null
}
```

The audit row of the call (`key.create`) names the caller and the new key's id; its detail carries `platform_admin`.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "a key request needs a name and a role ...", "code": "invalid_request"}` | No `role`, an unknown role, or a body that is not a key request |
| `400` | `{"code": "invalid_request"}` | `platform_admin` with a role other than `admin` |
| `403` | `{"error": "insufficient permissions"}` | Caller is not a platform admin key |
| `500` | `{"error": "failed to create API key"}` | Database error |

### POST /v1/auth/ws-ticket

Exchange a Bearer token for a single-use WebSocket ticket. The ticket can be passed as a query parameter on WebSocket upgrade requests, avoiding long-lived API keys in URLs.

**Capacity & lifecycle:** Tickets are stored in an in-memory store
bounded to **1024 unconsumed tickets** with a **60-second TTL**.
Tickets are single-use — the first WebSocket upgrade consuming the
ticket invalidates it. If the store reaches capacity, the ticket
nearest to expiry is evicted; rapid `/v1/auth/ws-ticket` calls
without consumption can silently exhaust capacity. Plan ticket
issuance to match your client connection rate; if you hold a
ticket but disconnect without upgrading, the ticket is wasted and
you must request a new one.

**Request:** Bearer token in `Authorization` header. No request body.

**Response:** `200 OK`

```json
{
  "ticket": "a3f8c1d2-b4e5-6789-0abc-def123456789",
  "expires_in_seconds": 60
}
```

The ticket is single-use and expires after 60 seconds. See the [WebSocket Protocol](../websocket-protocol/) reference for how tickets are used during connection upgrade.

### GET /v1/auth/keys

List all API keys. No hashes or plaintext values are returned. Requires admin role.

**Response:** `200 OK`

```json
{
  "keys": [
    {
      "id": "f47ac10b-58cc-4372-a567-0e02b2c3d479",
      "name": "ci-deploy",
      "permissions": "admin",
      "tenant_id": null,
      "is_admin": false,
      "created_at": "2026-04-02T14:30:00+00:00",
      "revoked": false
    }
  ]
}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `403` | `{"error": "insufficient permissions"}` | Caller does not have admin role |
| `500` | `{"error": "failed to list API keys"}` | Database error |

### DELETE /v1/auth/keys/{key_id}

Revoke an API key. The key is invalidated at once on every replica (each one clears its key cache on the revocation notice).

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

Create an API key scoped to a specific tenant. Only `is_admin` (god-mode) keys can create tenant-scoped keys.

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
| `role` | string | yes | Key role: `"admin"`, `"write"`, `"read"` or `"agent"`. A request with no `role`, or an unknown one, answers `400`. Give `"agent"` to the key of an execution agent. |
| `platform_admin` | boolean | no | Must be absent or `false`: a tenant key is never a platform admin key. `true` answers `400`. |

**Response:** `201 Created`

```json
{
  "id": "b58cc437-2a56-70e0-2b2c-3d479f47ac10",
  "name": "acme-worker",
  "key": "clk_x9y8z7w6v5u4t3s2r1q0p9o8n7m6l5k4",
  "permissions": "write",
  "tenant_id": "tenant_acme",
  "is_admin": false,
  "created_at": "2026-04-02T15:00:00+00:00"
}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `403` | `{"error": "admin access required"}` | Caller is not an `is_admin` (god-mode) key |
| `500` | `{"error": "failed to create API key"}` | Database error |

### GET /v1/tenants/{tenant_id}/keys

List the API keys scoped to a tenant. **Tenant-admin** — a caller with the
`admin` role within `{tenant_id}` may list its own tenant's keys; a god-mode
(`is_admin`) key may list any tenant's. No hashes or plaintext are returned.

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier (schema name) |

**Response:** `200 OK` — same key-listing shape as `GET /v1/auth/keys`, filtered to the tenant.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `403` | `{"error": "insufficient permissions"}` | Caller is not a tenant-admin for `{tenant_id}` (and not god-mode) |
| `500` | `{"error": "failed to list API keys"}` | Database error |

### PATCH /v1/tenants/{tenant_id}/keys/{key_id}

Set or clear the highest [priority](../../explanation/priority/#a-limit-on-a-key)
a key of the tenant may set (CLOACINA-T-1123). **Tenant-admin.** The key must
belong to `{tenant_id}` and not be revoked.

**Request body:**

```json
{ "max_priority": 2 }
```

`max_priority` is 0 (the highest) to 10, or `null` to clear it: the key then
has the default of its role. The new limit applies to the key's next request
on every server, and to the next run of each package and schedule the key set
a priority for.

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

Revoke a tenant-scoped API key. **Tenant-admin.** The handler additionally
verifies the target key belongs to `{tenant_id}`, so a tenant-admin cannot
revoke another tenant's keys.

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
| `403` | `{"error": "insufficient permissions"}` | Caller is not a tenant-admin for `{tenant_id}`, or the key belongs to a different tenant |
| `404` | `{"error": "key not found or already revoked"}` | Key does not exist or was already revoked |

## Local Accounts

Local accounts are username/password identities scoped to a tenant. They log in
via `POST /v1/auth/local/login` (see [Login and Sessions](#login-and-sessions)) to
mint API keys. All management endpoints are **tenant-admin** — a caller with the
`admin` role within `{tenant_id}` manages that tenant's accounts; god-mode
(`is_admin`) may manage any tenant's.

| Method | Path | Auth | Purpose |
|--------|------|------|---------|
| `POST` | `/v1/tenants/{tenant_id}/accounts` | Tenant-admin | Create a local account in the tenant. |
| `GET`  | `/v1/tenants/{tenant_id}/accounts` | Tenant-admin | List the tenant's local accounts. |
| `DELETE` | `/v1/tenants/{tenant_id}/accounts/{account_id}` | Tenant-admin | Disable a local account. |
| `POST` | `/v1/tenants/{tenant_id}/accounts/{account_id}/password` | Tenant-admin | Reset an account's password. |

**Errors** (all four): `403` `{"error": "insufficient permissions"}` when the
caller is not a tenant-admin for `{tenant_id}` (and not god-mode).

## Tenant Management

Tenants are isolated PostgreSQL schemas. Each tenant gets its own schema, database user, permissions, and migrations.

> **Note:** The `tenant_id` used in URL paths (e.g., `/v1/tenants/{tenant_id}/workflows`) corresponds to the `schema_name` value used when creating the tenant via `POST /v1/tenants`.

### POST /v1/tenants

Create a new tenant. **Admin-only** (requires an `is_admin` key).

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
| `name` | string | yes | Tenant identifier — doubles as the Postgres schema name **and** the database username. Must be alphanumeric + underscore (validated server-side). |
| `description` | string | no | Operator-facing metadata; surfaced in audit logs and listing responses. |
| `password` | string | no | Optional password. Omit or set `null` to trigger auto-generation (32 chars, ~202 bits entropy). |

> **Breaking change:** the previous body
> shape `{schema_name, username, password}` is no longer accepted.
> Direct API consumers must migrate to `{name, description?, password?}`.
> The schema name and database username are both derived from `name`
> to keep the public API ergonomic.

**Response:** `201 Created`

```json
{
  "name": "tenant_acme",
  "username": "tenant_acme",
  "description": "ACME Corp production tenant"
}
```

> **Security:** The tenant password is **never returned** in the response, even when auto-generated. The password is set during provisioning and is not surfaced over the API. Operators who need the password must capture it at provisioning time via the database admin tooling, not via this endpoint.

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `tenant_creation_failed` | The name is not a valid tenant name. The message says why. |
| `403` | `admin_required` | Caller is not an `is_admin` key. |
| `409` | `tenant_exists` | A tenant of this name exists. The message is `tenant '<name>' already exists`. |
| `409` | `tenant_namespace_taken` | A tenant of another name has this name's Kubernetes namespace (`cloacina-tenant-<t>`): the two names differ only in case, in `_` runs at the ends or inside, or after the 47th character. The message names the other tenant and the namespace. |
| `500` | `internal_error` | The database refused or failed the create. The body holds a fixed text; the cause is in the server log under the response's `x-request-id`. |

### GET /v1/tenants

List all tenant schemas.

**Response:** `200 OK`

```json
{
  "tenants": [
    {"schema_name": "tenant_acme"},
    {"schema_name": "tenant_globex"}
  ]
}
```

**Errors:**

| Status | Body |
|---|---|
| `500` | `{"error": "internal error: <operation>; the server log has the detail under this response's x-request-id"}` |

### DELETE /v1/tenants/{schema_name}

Remove a tenant via the **teardown orchestration**. **Admin-only** (requires an `is_admin` key).

The steps are top-down and each emits a structured audit event with
duration:

1. **Revoke API keys** for the tenant and delete its WebSocket tickets
   (closes the auth surface — new requests against the tenant start
   failing immediately). Every server clears its key cache on the
   revocation notice.
2. **Evict the tenant's `DefaultRunner`** from `TenantRunnerCache`,
   awaiting a bounded graceful drain (`--tenant-deletion-drain-timeout-s`
   server flag, default 30s). Past the timeout the runner is
   **hard-evicted** — any task that ignored cooperative cancellation
   will error on its next DB write once step 5 drops the schema.
3. **Evict the tenant's `Database`** from `TenantDatabaseCache`
   (releases the per-tenant connection pool).
4. **Remove the tenant's compiler and agents** and delete its limit,
   desired count, pools and agent rows, holding the fleet lock (waits
   up to 30 s for it).
5. **Delete the tenant's admin-schema rows and drop the schema + user**
   via `DatabaseAdmin::remove_tenant` (CASCADE), in one transaction;
   each lock wait is bounded to 5 s. The audit rows stay. See
   [Decommission a tenant](../../how-to/service/decommission-a-tenant/#what-the-delete-removes-and-what-stays).

Per-step failures bail out; earlier steps stay committed (each step
is idempotent), so a retry resumes from the failure point. The
caller sees a single `200` on overall success or a `400` /
`500` with the failing step's error if any step fails.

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

The `revoked_keys` field counts API keys revoked in step 1.
`runner_evicted` / `db_cache_evicted` are `true` if the cache had a
live entry at teardown time (false if the cache was cold — still a
successful teardown).

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `tenant_removal_failed` | The name is not a valid tenant name. Steps 1-3 may have committed. |
| `500` | `internal_error` | Step 1 (key revocation) failed and steps 2-4 were not attempted, or step 4 (schema drop) failed after steps 1-3. Retry is idempotent. The cause is in the server log under the response's `x-request-id`. |
| `403` | `admin_required` | Caller is not an `is_admin` key. |

## Tenant Secrets

Tenant-scoped, encrypted [secrets](../../explanation/service/secrets/) —
named bundles of named fields a workflow references by name. **All five routes
require a tenant `admin` key** (the caller is confined to `{tenant_id}`), and all
return `503 secrets_not_configured` when the server has no `CLOACINA_SECRET_KEK`
configured. **Reads are metadata-only** — list and get return names, field
names, and timestamps, never a plaintext or ciphertext value.

| Method + path | Purpose |
|---|---|
| `POST /v1/tenants/{tenant_id}/secrets` | Create a secret from a `{ "name": ..., "fields": { field: value, ... } }` body. Returns `201` with metadata only. `409 secret_exists` if the name is taken. |
| `GET /v1/tenants/{tenant_id}/secrets` | List secret metadata (names, field names, timestamps). No values. |
| `GET /v1/tenants/{tenant_id}/secrets/{name}` | One secret's metadata. No values. `404 secret_not_found` if absent. |
| `PUT /v1/tenants/{tenant_id}/secrets/{name}` | Rotate values in place from a `{ "fields": { ... } }` body. Returns metadata only; the next fire sees the new value. `404 secret_not_found` if absent. |
| `DELETE /v1/tenants/{tenant_id}/secrets/{name}` | Delete a secret. `404 secret_not_found` if absent. |

Metadata responses carry `id`, `name`, `field_names`, `created_at`, and
`updated_at`. Managing secrets is documented in
[Manage Secrets](../../how-to/service/manage-secrets/).

## Trusted Keys

The keys a tenant trusts for [package signing](../../how-to/service/security/package-signing/).
A trusted key is an Ed25519 public key. With `--require-signatures`, an upload
to the tenant passes when its signer is a live trusted key of the tenant, or of
the server-wide org if one is set (see [Signature verification](#signature-verification)).

**All three routes need the permission `trusted_keys.manage` in `{tenant_id}`**:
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

`fingerprint` is the SHA-256 of the public key, as hexadecimal: a signature
names its signer by this value. `id` is what a revoke takes. A row of the list
has the same fields.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_request` | Neither key field, both key fields, or a name longer than 255 bytes. |
| `400` | `invalid_public_key` | The PEM is not an Ed25519 public key, or `public_key` is not 64 hexadecimal characters. |
| `409` | `trusted_key_exists` | The tenant already has this key, live or revoked. A revoked key cannot be added again. |

### DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}

Revokes the key: no upload passes with it after, unless the server-wide org
also trusts the same key. The row stays, with `revoked: true`.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_key_id` | `key_id` is not a UUID. |
| `404` | `trusted_key_not_found` | No key with this id in this tenant. The id of another tenant's key gives the same answer, and that key is not revoked. |

An add and a revoke each write a row to the audit record
(`trusted_key.add`, `trusted_key.revoke`); the list writes none.

## Audit

The audit record: who did what, when, in which tenant. One row per
control-plane action, written after the action succeeds, and one row per
authorization denial on those actions. The list of actions and the meaning of
each field are in [Read the Audit Record](../../how-to/service/security/audit-record/).

| Method + path | Auth | Purpose |
|---|---|---|
| `GET /v1/tenants/{tenant_id}/audit` | Tenant-admin | The rows of one tenant, newest first. |
| `GET /v1/audit` | Platform admin | Every row, newest first. `?tenant=` narrows to one tenant. |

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

`total` is the number of rows in the page. `next_cursor` is the `id` of the
last row when the page is full, else `null`; pass it as `cursor` to read the
next (older) page.

**Errors:**

| Status | Code | Condition |
|---|---|---|
| `400` | `invalid_pagination` | `limit` is outside `1..=200` |
| `400` | `invalid_request` | `since` or `until` is not an RFC 3339 time |
| `403` | `tenant_access_denied` / `insufficient_permissions` / `admin_required` | Caller is not an admin of the tenant, or not a platform admin for `GET /v1/audit` |

## Workflow Packages

Workflow packages are `.cloacina` archives uploaded via multipart form data, scoped to a tenant.

### POST /v1/tenants/{tenant_id}/workflows

Upload a workflow package.

**Content-Type:** `multipart/form-data`

**Form fields:**

| Field | Type | Description |
|---|---|---|
| `file` | binary | The `.cloacina` package archive |
| `signature` | text, optional | The detached signature of the archive: the JSON text of the `.sig` file that `cloacinactl package pack --sign` writes. Needed when the server runs with `--require-signatures`; checked whenever it is sent |

The fields are read by name, in either order. The `signature` field is at
most 16 KiB. Its JSON:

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

The signature is made over the 32 bytes of the SHA-256 of the archive.
`signed_at` is not covered by it and the server does not keep it. See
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
  "tenant_id": "tenant_acme"
}
```

The new version is a **candidate**: it waits for its build. The version that
is in service stays active and loaded until the build of the new one succeeds;
then the two are swapped in one transaction. If the build fails, the old
version stays in service. An upload of the same bytes returns the same
`package_id`. A version number can be uploaded once per package. See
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
| `400` | `{"error": "<detail>", "code": "upload_failed"}` | Package validation or registration failure. This includes a Python package that the server's Python cannot run: `requires_python` excludes it, or the dependencies are vendored for another Python `major.minor` |
| `400` | `{"error": "package '<name>' declares dependencies in pyproject.toml (…) and has no requirements.lock and no vendor/ folder. Run 'cloacinactl package build' …", "code": "python_dependencies_not_locked"}` | A Python package with dependencies and no `vendor/` folder has no `requirements.lock`, or its lock file fails the compiler's checks (an option line, a URL or a path, a pin with no `--hash`, a dependency not pinned; the error names the line). The checks of `cloacinactl package validate` and the compiler. Nothing is stored and no build is queued |
| `413` | `{"error": "package too large: the upload is <N> bytes (<M> MiB), and the limit of this server is <L> bytes (<K> MiB). …", "code": "package_too_large"}` | The upload is larger than `--max-package-bytes` (`CLOACINA_MAX_PACKAGE_BYTES`, default 100 MiB) |
| `500` | `{"error": "internal registry error"}` | Registry initialization failure |

### GET /v1/tenants/{tenant_id}/workflows

List all registered workflows for a tenant.

**Response:** `200 OK` — `{tenant_id, items, total}` envelope
(`total` is the page size, not a table count).

```json
{
  "tenant_id": "tenant_acme",
  "items": [
    {
      "id": "d290f1ee-6c54-4b01-90e6-d701748f0851",
      "package_name": "etl_pipeline",
      "version": "1.2.0",
      "description": "Extract, transform, and load data",
      "tasks": ["extract", "transform", "load"],
      "created_at": "2026-04-01T10:00:00+00:00",
      "uploaded_by": "oidc:https://idp.example:sub-123"
    }
  ],
  "total": 1
}
```

`uploaded_by` is who uploaded the package: the login identity, or the name of
the API key. It is read from the [audit record](#audit) and is `null` for a
package uploaded before the audit record existed. The workflow detail response
carries the same field.

### GET /v1/tenants/{tenant_id}/workflows/{name}

Get details for a specific workflow by package name.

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

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "workflow 'etl_pipeline' not found"}` |

### GET /v1/packages/needs-new-build

The packages of every tenant that need a new publish, for an upgrade across
a plugin interface change. Platform admin key (`workflows.read` and the
platform admin flag).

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

Return the original source files retained in the package's `.cloacina`
archive, surfaced **read-only** for display. Source is
independent of build state, so it's available even while a package is
building or after a failed build. `name` may be a package name or a
package UUID (matching `GET .../workflows/{name}`).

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

Pause a workflow. Blocks new executions of the workflow
(manual **and** triggered) until resumed. In-flight executions are
unaffected. `name` may be the workflow name or package name. Requires a
`write`-or-better key.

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

The `status` field is `"paused"` here and `"resumed"` on the resume
route; `paused` reflects the resulting state. The same `paused` flag
surfaces on `GET .../workflows/{name}`.

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "workflow 'etl_pipeline' not found"}` |

### POST /v1/tenants/{tenant_id}/workflows/{name}/resume

Resume a paused workflow. New executions are accepted
again. Same response shape as `/pause` with `status: "resumed"` and
`paused: false`. Requires a `write`-or-better key.

### Package versions

A package keeps every version that was uploaded. Each row has a build state
(`pending`, `building`, `success`, `failed`, `skipped`) and a `superseded` flag:

| `superseded` | `build_status` | State | Meaning |
|---|---|---|---|
| `false` | `success` | active | In service. At most one per package. |
| `false` | `pending`, `building` | candidate | Waits for its build. The active version is not touched. |
| `false` | `failed` | failed | The build failed. The active version is not touched. |
| `true` | `success` | superseded | Was active. Can be made active again. |
| `true` | `skipped` | skipped | A newer upload or an activation replaced it before it was built, or while it was building. It is never built or made active again. `build_error` names the version that replaced it. |
| `true` | other | abandoned | A candidate that a newer upload or an activation replaced, after its build failed. |

`build_status` is a string, and a later release can add a value. A client
shows a value it does not know as it is. Rows that a server before
`skipped` left `pending` and superseded become `skipped` at the upgrade, with
a reason that does not name the newer version.

An execution runs all its tasks on the version it started with: with the agent
fleet, the first task that is dispatched pins the active version for the
execution, and later tasks get the same artifact after a newer version becomes
active. See [Execution Agent Fleet](../../explanation/service/execution-agent-fleet/)
for the limits of this rule.

#### GET /v1/tenants/{tenant_id}/workflows/{name}/versions

List every stored version of the package `name`, newest upload first. Requires
a `read`-or-better key. `404 workflow_not_found` when the package has no
versions.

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
its metadata document from its stored build. The field is absent otherwise.

#### POST /v1/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate

Make an earlier built version the active one. There is no rebuild: the stored
build is put back in service on the next reconcile pass. The version that was
active becomes superseded, and a candidate that waits for a build ends
`skipped`.
The paused flag of the package is kept. Executions that already run stay on the
version they started with. The call is idempotent for the active version.
Requires a `write`-or-better key. No request body.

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
archives. Deleting the active version does not make an earlier version
active: use the activation route for that.

| Build state of the version | Result |
|---|---|
| `success`, `pending`, `failed` | Removed. `200`, and one `package.delete` audit row. |
| `building` | Refused: `409 package_building`. Nothing is removed. Delete it when the build ends. |
| no such name and version | `404 workflow_not_found`. |

A refused or missing delete writes no audit row. A later upload of the same
bytes makes a new package row.

A delete removes the version's row and what the compilers built for it: the
library per target and the vendored Python set per platform
(`package_artifacts`) and the bundled providers (`package_providers`), in one
transaction. After it, an agent fetch by a digest of the version finds nothing.
While an execution that has not finished (status other than `Completed`,
`Failed` or `Cancelled`) is pinned to the version, the delete is refused with
`409` and nothing is removed: its later tasks are dispatched from that version.
Let the executions finish, or cancel them, then delete again.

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

Persistent, named parameter bindings for a workflow — optionally on their
own cron schedule (CLOACI-T-0894). An instance is "this workflow, with
these params, on this cadence"; the web UI lists them on the workflow
detail page and `cloacinactl instance` drives the same endpoints.

| Endpoint | Purpose |
|---|---|
| `POST /v1/tenants/{tenant_id}/workflows/{name}/instances` | Create an instance. Body: `{"instance_name": "...", "params": {...}, "cron": "0 2 * * *", "timezone": "UTC", "enabled": true, "catchup_policy": "skip", "max_active_runs": 1}` — `params`, `cron`, `timezone`, `enabled`, `catchup_policy` and `max_active_runs` are optional (no `cron` = unscheduled binding). `catchup_policy` is `skip` (default) or `run_all`. `max_active_runs` is the most runs of the schedule active at once, 1 or more; omitted, a `run_all` schedule runs one fire time at a time and a `skip` schedule has no limit. A wrong value, or either option with no `cron`, is a `400` (`invalid_schedule_options`). A `params` entry that binds a secret (`{"$secret": "<stored>"}`) under a name the workflow's package does not declare is a `400` (`secret_not_declared`), and no instance is made. Returns `201` with the instance summary. |
| `GET /v1/tenants/{tenant_id}/workflows/{name}/instances` | List instances (`{items, total}` envelope; `limit`/`offset` paging). |
| `GET /v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}` | One instance's summary. |
| `DELETE /v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}` | Delete the instance (and its schedule). Returns `{"deleted": true, ...}`. |

Instance summary shape: `id`, `workflow_name`, `instance_name`, `params`,
`cron_expression`, `timezone`, `catchup_policy`, `max_active_runs` (when one
is declared), `enabled`, `paused`, `next_run_at`, `last_run_at`, `created_at`.

### Backfills

A backfill runs a workflow once for each fire time of a cron expression from
`start` to `end`, oldest first, with its own limit on active runs
(CLOACINA-T-1020). `cloacinactl backfill` drives the same endpoints. See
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

`completed` and `failed` are counted from the run history; runs deleted by the
run history retention job are not counted.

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
holds at most 1000 entries; `failed_intervals_truncated` is `true` when the
backfill has more. `status` is `Failed`, `Cancelled`, or `NotStarted` (no run
could be started, and `execution_id` is absent).

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_backfill` | `start` or `end` is not an RFC 3339 timestamp; `end` is before `start`; the range holds no interval or more than 100,000; `max_active_runs` is 0; `cron` is omitted and the workflow does not have exactly one cron schedule. |
| `400` | `invalid_cron` | The cron expression or the timezone is not valid. |
| `400` | `backfill_params_invalid` | `params` is not an object or does not match the declared params of the workflow. |
| `400` | `invalid_request` | `{id}` is not a UUID. |
| `404` | `backfill_not_found` | No backfill `{id}` for this workflow in this tenant. |
| `409` | `backfill_has_no_failed_interval` | Retry of a backfill with no failed interval. |

## Executions

### POST /v1/tenants/{tenant_id}/workflows/{name}/execute

Execute a workflow. Returns immediately with a scheduled execution ID.

**Request:**

```json
{
  "context": {
    "source_url": "s3://bucket/data.csv",
    "batch_size": 1000
  }
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `context` | object | no | JSON key-value pairs to inject into the workflow context |

**Response:** `202 Accepted`

```json
{
  "execution_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "workflow_name": "etl_pipeline",
  "tenant_id": "tenant_acme",
  "status": "scheduled"
}
```

**Errors** (envelope per [API Error Envelope](../api-error-envelope/)):

| Status | `code` | Cause |
|---|---|---|
| `400` | `workflow_input_invalid` | The submitted `context` failed validation against the workflow's `declared_params`. Undeclared workflows accept free-form context and never raise this. |
| `400` | `invalid_interval` | The `context` sets `interval_start` or `interval_end` and they are not two RFC 3339 timestamps with `interval_end` after `interval_start`. A context with neither key is not checked. |
| `400` | `secret_not_declared` | The `context` binds a secret (`{"$secret": "<stored>"}`) under a name the workflow's package does not declare, in the stored metadata document of its active version. A package with no stored document declares nothing. No run is made. |
| `400` | (other) | Generic execution failure (`{"error": "<detail>"}`). |
| `409` | `workflow_paused` | The workflow is paused; resume it before executing. |

### GET /v1/tenants/{tenant_id}/executions

List workflow executions for a tenant. Supports filtering and
pagination (previously these query params
were silently discarded).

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
      "pipeline_name": "etl_pipeline",
      "status": "running",
      "started_at": "2026-04-02T14:35:00+00:00",
      "completed_at": null
    }
  ],
  "total": 1
}
```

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
  "status": "Completed"
}
```

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "invalid execution ID"}` | `exec_id` is not a valid UUID |
| `404` | `{"error": "<detail>"}` | Execution not found |

### POST /v1/tenants/{tenant_id}/executions/{exec_id}/cancel

Cancel a run (CLOACINA-T-1166). Needs `workflows.run` (a `write` or `admin`
key of the tenant). No request body.

In one transaction, a run that is `Pending`, `Running` or `Paused` goes
`Cancelled`, and each of its tasks that has not ended (`NotStarted`, `Ready`,
`Running`) goes `Cancelled`:

- A waiting task never starts.
- A task that runs on an agent: the server stops its wait for the result at
  once and tells the agent to stop the task. What the agent reports after
  changes nothing.
- A task that runs in the server's own process (a server with no agent fleet)
  runs to its end. Its result changes nothing: the task and the run stay
  `Cancelled`.

The run's event log gets `workflow_cancelled`. With run-finished notices on
for cancelled runs, the alert webhook gets one.

A run that has ended (`Completed`, `Failed` or `Cancelled`) is left as it is:
the answer is `200` with `cancelled: false` and the run's status.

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
| `status` | The run's status after the call |
| `cancelled` | `true` when this call cancelled the run; `false` when it had ended |
| `tasks_cancelled` | How many tasks this call moved to `Cancelled` |
| `agents_told` | How many of them ran on an agent that was told to stop |

The audit record gets `execution.cancel`, with the run id as target.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "invalid execution ID"}` | `exec_id` is not a valid UUID |
| `403` | `{"code": "insufficient_role", ...}` | The key cannot run workflows (`read`) |
| `403` | `{"code": "tenant_access_denied", ...}` | The key is of another tenant |
| `404` | `{"code": "execution_not_found", ...}` | No run of this tenant has the id |

### GET /v1/tenants/{tenant_id}/executions/{exec_id}/events

Get the execution event log for a specific execution.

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
      "created_at": "2026-04-02T14:35:01+00:00",
      "sequence_num": 1
    },
    {
      "id": "b2c3d4e5-f6a7-8901-bcde-f12345678901",
      "event_type": "task_completed",
      "event_data": "{\"task_id\": \"extract\"}",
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

List the per-task status rows for a single execution — the task-level breakdown
of an execution's progress. **Tenant-scoped read.**

**Path parameters:**

| Parameter | Type | Description |
|---|---|---|
| `tenant_id` | string | Tenant identifier |
| `exec_id` | UUID | Execution identifier |

**Response:** `200 OK` — the execution's tasks with their individual statuses.

`status` is one of `NotStarted`, `Ready`, `Running`, `Completed`, `Failed`,
`Skipped` and `Cancelled` (the run was cancelled before the task ended). The
set is open: a client shows a status it does not know as it is.

Each task has `last_error` (the message of the failure of its last attempt),
`error_details` (the traceback of a failed Python task, or the reason of a
skipped or abandoned task; `null` when there is none) and `log_url` (the URL
of the attempt's logs in your log stack; `null` unless the server has
`--task-log-url-template`). See
[Find a Task's Logs](../../how-to/service/find-a-tasks-logs/).

`attempt_errors` lists the error of each failed attempt of the task, oldest
first, also for a task that was retried and then succeeded. Each entry has
`attempt` (from 1), `message`, `details` (the traceback, at most 16 KiB, or
`null`) and `failed_at` (RFC 3339). It is empty when no attempt failed. For a
failed task the last entry is the error in `last_error` and `error_details`.

`wait_reason` says why a task waits while the agent fleet puts it off:
`{"code": "...", "message": "..."}`. It is `null` when the task does not
wait, once it is placed on an agent or starts, and after it ends. The message
names the tenant, the pool and the numbers. The codes are an open set; a
client shows a code it does not know with its message.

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
tasks of the pool, on each tick where the max holds back a scale-up, and
clears them on the tick where it no longer does. While a task has one, a
put-off of the dispatcher for `no_capacity` or `no_agent` keeps it; a
put-off for another code replaces it, and the autoscaler does not write over
that code. Placement clears every code.

**Errors:**

| Status | Body |
|---|---|
| `400` | `{"error": "invalid execution ID"}` |
| `404` | `{"error": "<detail>"}` |

### GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output

The end of what each attempt of a task wrote on stdout and stderr, as one
stream (CLOACINA-T-1091). It is kept for tasks that ran in an agent's worker
process, for attempts that succeeded and failed alike, and shows when the
attempt has ended. **Tenant-scoped read:** the same role that reads the run.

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

`attempts` is in attempt order. `output` holds at most the server's
`--task-output-max-bytes` (256 KiB by default); when `cut` is `true` its start
was dropped, and `total_bytes` says how much the attempt wrote. The exact
values of the attempt's own secrets are `***` when the agent masks them. The
list is empty for a task whose output was not kept (an `inline` task, the
in-process executor, a task of another execution). Stored output is deleted
after `--task-output-retention-days` (30 by default), and with its run by
run-history retention. See
[The end of a task's output](../../how-to/service/find-a-tasks-logs/#the-end-of-a-tasks-output).

**Errors:**

| Status | Body |
|---|---|
| `400` | `{"error": "invalid execution or task ID"}` |

## Triggers

Read-only listing of cron and trigger schedules.

### GET /v1/tenants/{tenant_id}/triggers

List all schedules (cron and trigger) for a tenant. Supports
pagination.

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
  ]
}
```

`last_poll_at` is the scheduler's most recent evaluation of a
`trigger`-type schedule (`null` for cron schedules or never-polled
triggers); the next poll is due `poll_interval_ms` after it. The web UI
derives the live poll cadence on the Triggers page from this field.

`last_poll_error` says why the last poll of a trigger gave no answer: no
agent of the tenant could take it, no answer came in time, the agent refused
it, or the trigger returned an error (CLOACINA-T-1077). Nothing fired for that
poll. It is `null` after a poll that answered fire or skip, and on cron rows.
The trigger detail (`GET /v1/tenants/{tenant_id}/triggers/{name}`) has it in
`schedule`.

### GET /v1/tenants/{tenant_id}/triggers/{name}

Get trigger details and recent executions. Matches by trigger name or workflow name.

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

Manually fire a trigger, **fanning out to every workflow it drives**:
the workflow its `on = ..` schedule names, plus every workflow that
subscribes to it with `#[workflow(triggers = [..])]`, each started once.
One operator action instead of running each workflow by hand. An optional `event` is merged into each fired workflow's context
(alongside the trigger metadata) and validated against the trigger's
declared pass-through schema (see `/interface` below). The started
executions are marked `manual`. `name` resolves by
trigger name or workflow name.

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

`fired` is the fan-out count (how many workflows were started: the
`on = ..` workflow and the subscribers); `executions` lists each
`(workflow_name, execution_id)`.

**Errors:**

| Status | Body | Cause |
|---|---|---|
| `400` | `{"error": "<detail>"}` | `event` does not match the trigger's declared pass-through schema. |
| `404` | `{"error": "<detail>"}` | The trigger drives no workflow: it has no `on = ..` schedule and no `#[workflow(triggers = [..])]` subscriber. |

### GET /v1/tenants/{tenant_id}/triggers/{name}/interface

The trigger's declared pass-through schema: the union of
the declared params of every workflow subscribed to this trigger. Empty
`slots` means an untyped trigger (free-form event). Read-only discovery
— the same slots back the validation in `/fire`, and the web UI builds a
typed fire form from them.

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

The `slots` shape matches the [declared input interface](#get-v1healthreactorsaccumulatorsnameinterface)
used by the computation-graph surfaces (`name` / `schema` / `required`,
with an optional `default`).

### POST /v1/tenants/{tenant_id}/triggers/{name}/pause

Pause a schedule. Resolves the schedule by trigger name
or workflow name (same as `GET .../triggers/{name}`) and sets it paused
so the scheduler stops firing it. Works for **both** `trigger` and
`cron` schedules. In-flight executions are unaffected; this only gates
new ones. Requires a `write`-or-better key.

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

`id` is the schedule UUID; `name` echoes the name the schedule was
addressed by; `paused` reflects the resulting state.

**Errors:**

| Status | Body |
|---|---|
| `404` | `{"error": "trigger 'my_trigger' not found"}` |

### POST /v1/tenants/{tenant_id}/triggers/{name}/resume

Resume a paused schedule. Re-arms it on the normal
schedule; missed fires are **not** caught up (skip policy). Same
response shape as `/pause` with `status: "resumed"` and `paused: false`.
Requires a `write`-or-better key.

## Computation Graph Health

Health endpoints for the computation graph system. These endpoints require authentication.

### GET /v1/health/accumulators

List accumulators visible to the caller, with health **and freshness**
. Results are filtered by each accumulator's authorization policy.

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
| `status` | object/string | Free-form health value, retained for back-compat; `state` is the typed form. |

> Staleness is derived client-side from `last_event_at` age (the web UI flags a
> source as degraded when it hasn't emitted within its freshness window).

### GET /v1/health/graphs

List loaded computation graphs with their health status. `paused` reports the pause state of the graph's reactor.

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

`source_package` is populated only on the single-graph detail endpoint;
the list leaves it `null`.

### GET /v1/health/graphs/{name}

Get health details for a specific computation graph.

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

List loaded reactors visible to the caller.
**Reactor-first:** reactors are standalone (a graph binds to a reactor,
not vice versa), so a reactor with no graph bound appears here even
though `GET /v1/health/graphs` omits it. Visibility reuses the same
tenant gate as graphs.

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

Recent fires for a reactor, newest first. Makes the reactive
layer observable: what fired, whether it completed, how long it took, and why it
failed.

**Query parameters:** `limit` (optional, default `50`, max `200`).

**Response:** `200 OK`

```json
{
  "items": [
    { "fired_at": "2026-06-21T20:21:51.300+00:00", "ok": true,  "error": null, "duration_ms": 1 },
    { "fired_at": "2026-06-21T20:21:49.297+00:00", "ok": false, "error": "node 'evaluate' failed: …", "duration_ms": 4 }
  ],
  "total": 2
}
```

### GET /v1/health/reactors/{name}/fires/timeseries

Fire counts per minute for the last 60 minutes, oldest → newest,
gaps filled with `0`; the last entry is the current minute. Backs the
fire-activity heatmap in the web UI.

**Response:** `200 OK`

```json
{ "buckets": [0, 0, 0, 2870, 6906, 26] }
```

> Both fires endpoints are tenant-gated by the same visibility check as
> `GET /v1/health/graphs`.

### POST /v1/health/reactors/{name}/fire

Manually fire a reactor. `force_fire` fires with the reactor's
current cache; `fire_with` injects typed per-source `inputs` first, then fires.

**Request body:**

```json
{ "mode": "fire_with", "inputs": { "orderbook": { "best_bid": 100.1, "best_ask": 100.4 } } }
```

`mode` defaults to `force_fire` (where `inputs` is ignored). Each value in
`inputs` is validated against that source's declared slot schema (see
`/interface` below) and serialized to the boundary wire encoding server-side.
A `mode` the server does not know is refused.

**Response:** `200 OK`

```json
{ "reactor": "orderbook_rx", "mode": "fire_with", "sources_injected": ["orderbook"] }
```

`mode` in the answer is a string: `force_fire` or `fire_with` in this
release. A client reads a value it does not know without failing; the Rust
type `FireModeInfo` reads it as `Unknown`.

### POST /v1/health/accumulators/{name}/inject

Push a single typed event into a running accumulator — the REST
analogue of the accumulator WebSocket push.

**Request body:** `{ "event": { "best_bid": 100.1, "best_ask": 100.4 } }`

### GET /v1/health/{reactors|accumulators}/{name}/interface

The declared input interface: the typed slots an
operator supplies to `fire_with` / `inject`. Slot schemas are derived from the
boundary type **when it derives `schemars::JsonSchema`** — otherwise `schema` is
an empty/permissive `{}`. The web UI renders these as typed forms.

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

These endpoints manage a tenant's **agent-capacity limit** and **self-service
fleet scaling** — the per-tenant control plane. They
set a `desired_count` (the operational target the
[fleet actuator](../../explanation/service/execution-agent-fleet/#pluggable-actuators--substrate-guard)
and autoscaler reconcile toward); they do **not** themselves start containers.

Authorization is enforced server-side by the route authz table:

- **Reading** a tenant's limit or fleet view is **tenant-scoped read** — a caller
  may read only its own tenant. Cross-tenant access is denied (`403`,
  `tenant_access_denied`); a god-mode (`is_admin`) key may read any tenant.
- **Provisioning / deprovisioning** is **tenant-admin** — a tenant self-services
  its OWN fleet (god-mode bypasses; cross-tenant is denied).
- **Setting / clearing** a tenant's limit is **platform-admin only** (`is_admin`
  god-mode); a tenant cannot raise its own ceiling (NFR-004).

### GET /v1/tenants/{tenant_id}/limits

The tenant's effective agent-capacity limit. Tenant-scoped read.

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
| `403` | `tenant_access_denied` | Caller's key is not scoped to `tenant_id` (and is not god-mode). |
| `500` | `internal_error` | Failed to read the limit. |

### POST /v1/tenants/{tenant_id}/limits

Set (or replace) a tenant's agent-capacity exception. **Platform-admin only.**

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
| `403` | `admin_required` | Caller is not an `is_admin` (god-mode) key. |
| `500` | `internal_error` | Failed to set the limit. |

### DELETE /v1/tenants/{tenant_id}/limits

Remove a tenant's exception (revert to the platform default).
**Platform-admin only.**

**Response:** `200 OK` — the resulting `TenantAgentLimitInfo`, now with
`tenant_override: null` and `effective_limit` equal to `default_max_agents`.

**Errors:** same as `POST .../limits`.

### Agent pools

A tenant's managed agents are grouped in pools; see
[Agent pools](../../explanation/service/execution-agent-fleet/#agent-pools).
Every tenant has the pool `default`. The limits and fleet routes of this
section are for `default`. A task that names a pool runs only on that pool's
agents, and a task with no pool runs on `default`
([How a task is placed](../../explanation/service/execution-agent-fleet/#how-a-task-is-placed)).
A pool's `cpu_limit` and `memory_limit` (its requests when it sets no limit)
are the size of one of its agents: the total the agent reports, and the most a
task of the pool can request.

#### GET /v1/tenants/{tenant_id}/pools

The tenant's pools, `default` first. Tenant-scoped read.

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

One pool, in the shape of a list item. Tenant-scoped read.

**Errors:** `401`; `403 tenant_access_denied`; `404 pool_not_found`; `500`.

#### PUT /v1/tenants/{tenant_id}/pools/{pool}

Create a pool, or replace its settings as a whole. **Platform-admin only.**
The pool name is lowercase letters, digits and `-`, 40 characters at most.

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

**Response:** `200 OK` — the pool, in the shape of a list item. The actuator
applies the settings on its next tick; a changed setting rolls the pool's agents.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `400` | `invalid_pool_settings` | The body is not the JSON object above (for example an unknown field, at any level), or a value is not valid: a malformed quantity, a request above its limit, a bad pool or ServiceAccount name, a bad label or annotation key, a label key the actuator sets itself, a bad CIDR block, port or protocol, an agent count that is missing or not allowed, a `min_agents` above `max_agents`. The message names the field. |
| `401` | (auth) | Missing or invalid API key. |
| `403` | `admin_required` | Caller is not an `is_admin` (god-mode) key. |
| `500` | `internal_error` | Failed to store the pool. |

The request refuses an unknown field; the answers of the pool routes do not.
A client reads an answer with a field it does not know, from a newer server,
and ignores that field.

#### DELETE /v1/tenants/{tenant_id}/pools/{pool}

Remove a pool. **Platform-admin only.** The server refuses while the pool has
agents: its `max_agents` must be 0 and no agent of it may be alive. It then
deletes the pool's Deployment and NetworkPolicy and removes the pool. The
pool's ServiceAccount stays. For `default` the call clears the pool's settings
and the pool stays.

**Response:** `204 No Content`

**Errors:** `401`; `403 admin_required`; `404 pool_not_found`;
`409 pool_has_agents`; `500`.

### GET /v1/tenants/{tenant_id}/fleet

The tenant's fleet-scaling view. Tenant-scoped read.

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
| `desired_count` | integer | The tenant's requested agent count (the target the actuator/autoscaler drive toward). |
| `actual_count` | integer | Agents currently registered for the tenant **in this server replica's** roster (a per-replica local view — the in-memory registry is not shared across replicas). |
| `effective_limit` | integer | The hard ceiling provisioning clamps to (override if set, else default). |
| `default_max_agents` | integer | Platform-wide default. |

**Errors:** same shape as `GET .../limits` (`401` / `403 tenant_access_denied` / `500`).

### POST /v1/tenants/{tenant_id}/fleet/provision

Request one more agent. Tenant-admin. Increments `desired_count` by 1 while it is
under the effective limit.

**Response:** `200 OK` — the updated `FleetScaleInfo`.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `401` | (auth) | Missing or invalid API key. |
| `403` | `tenant_access_denied` / `insufficient_permissions` | Caller's key isn't scoped to `tenant_id` (cross-tenant), or is scoped to it but lacks the `admin` role. God-mode bypasses both. |
| `409` | `at_capacity` | `desired_count` is already at the effective limit. Raise the limit (admin) or deprovision first. |
| `500` | `internal_error` | Failed to persist the new desired count. |

### POST /v1/tenants/{tenant_id}/fleet/deprovision

Release one agent. Tenant-admin. Decrements `desired_count` by 1 with a floor of
0 (deprovisioning at 0 is a no-op, not an error).

**Response:** `200 OK` — the updated `FleetScaleInfo`.

**Errors:** `401` / `403` (`tenant_access_denied` cross-tenant, or
`insufficient_permissions` for an in-tenant non-admin key) / `500` (same as
`provision`, without the `409`).

> **Auto-provision on tenant create.** `POST /v1/tenants` seeds the new tenant's
> `desired_count` to `min(CLOACINA_INITIAL_AGENTS, CLOACINA_DEFAULT_MAX_AGENTS)`
> (default `min(1, 4) = 1`; `0` disables). It is best-effort — a failure logs a
> warning but the tenant is still created — so a freshly created tenant's first
> `GET .../fleet` typically already shows `desired_count: 1`.

## Execution-Agent Fleet

When the server runs an execution-agent fleet, agents call a dedicated set of
endpoints to register, heartbeat, and return results. These are consumed by the
agents themselves, not by typical API clients. (For the tenant-facing
limit/provision surface that decides how many agents a tenant runs, see
[Tenant agent fleet](#tenant-agent-fleet) above.)

| Method | Path | Purpose |
|--------|------|---------|
| `POST` | `/v1/agent/register` | An agent announces itself and its advertised heartbeat interval (plus a pool of one-time ephemeral secret keys). |
| `POST` | `/v1/agent/heartbeat` | Liveness heartbeat; missing heartbeats let the sweeper evict the agent and reassign its in-flight work. The answer's `replenish_keys` is how many one-time keys the agent's pool lacks, the same on every replica. |
| `POST` | `/v1/agent/keys` | An agent replenishes its one-time ephemeral secret-key pool (used for HPKE-wrapped secret delivery, CLOACI-T-0861). The pool is one table that every replica reads. |
| `POST` | `/v1/agent/result` | An agent returns the outcome of a dispatched unit of work. |
| `POST` | `/v1/agent/undecodable` | An agent says that it cannot decode a pushed work packet, by the packet's delivery row id. The dispatch of that packet fails at once. |
| `GET`  | `/v1/agent/artifact/{digest}` | An agent fetches a content-addressed package artifact by digest. |
| `GET`  | `/v1/agent/source/{digest}` | An agent fetches a content-addressed **source** bundle by digest (for build-on-agent flows). |
| `GET`  | `/v1/agent/providers/{digest}` | An agent fetches a content-addressed **provider** bundle by digest. |
| `GET`  | `/v1/agent/python-vendor/{digest}?platform=<arch>-<os>` | An agent fetches the dependencies the compiler vendored for a Python package and the agent's platform. `200` with the archive, `204` when the package has no set for the platform, `400` without `platform`, `404` for an unknown digest. |

All of these require an authenticated key (any role); the roster/liveness
handlers scope work to the caller's tenant.

An agent belongs to the key that registered it. `POST /v1/agent/register`
with an `agent_id` that another tenant or another key holds answers
`409 agent_id_taken`; with no `agent_id` the server assigns a new one.
A key with no tenant registers no agent: `403 agent_no_tenant`. `heartbeat`, `keys` and `result` answer `404 agent_not_registered` for an
agent id that is not registered and `403 agent_access_denied` for an agent
that another key holds. A result changes task state only when it comes from
the agent the work packet is addressed to and carries the packet's
`dispatch_id`; see
[who may act as an agent](../../explanation/service/execution-agent-fleet/#who-may-act-as-an-agent).

`POST /v1/agent/undecodable` takes `agent_id`, `push_id` (the `id` of the
push frame), `error` and an optional `agent_version`. The agent check is the
one of `result`. The row must be addressed to that agent in its tenant: a row
of another recipient or tenant and an unknown `push_id` both answer
`404 delivery_row_not_found`, and a row that holds no work packet answers
`400 not_a_work_packet`; none of them changes state. See
[a packet the agent cannot decode](../../explanation/service/execution-agent-fleet/#a-packet-the-agent-cannot-decode).

See [Execution-Agent Fleet](../../explanation/service/execution-agent-fleet/)
for how the fleet coordinates, and [Deploy an Execution-Agent Fleet](../../how-to/service/deploy-an-execution-agent-fleet/) to run one.

## Admin & Operations

Operator-facing read endpoints for observing the fleet and build pipeline.
These are distinct from the agent-consumed `/v1/agent/*` endpoints above.

### GET /v1/agents

The execution-agent roster: the agents currently registered with this server
replica, with their advertised capacity and liveness. **Tenant-admin** — the
handler filters the roster to the caller's own tenant; a god-mode (`is_admin`)
key sees every tenant's agents.

**Response:** `200 OK` — the list of registered agents.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `403` | `insufficient_permissions` | Caller lacks the `admin` role. |

### GET /v1/compiler/status

Build-pipeline status from the compiler service (queue depth, recent build
outcomes). **Platform-admin only** (god-mode `is_admin` key).

**Response:** `200 OK` — the compiler / build-pipeline status.

**Errors:**

| Status | `code` | Cause |
|---|---|---|
| `403` | `admin_required` | Caller is not an `is_admin` (god-mode) key. |

## WebSocket Endpoints

The API server also exposes WebSocket endpoints for real-time interaction with computation graphs and event delivery:

- **`/v1/ws/accumulator/{name}`** -- push events into a graph accumulator
- **`/v1/ws/reactor/{name}`** -- send commands (force-fire, pause, resume) and query reactor state
- **`/v1/ws/delivery/{recipient}`** -- subscribe to at-least-once outbox deliveries (how execution events reach `cloacinactl execution events --follow` and SDK subscribers)

WebSocket connections authenticate via a single-use ticket obtained from `POST /v1/auth/ws-ticket`. See the [WebSocket Protocol](../websocket-protocol/) reference for connection details and message formats.

## Common Error Format

All error responses use a consistent JSON format:

```json
{"error": "<human-readable message>"}
```

Unmatched routes return:

```
404 Not Found
{"error": "not found"}
```

## Operational Caveats

These are non-obvious failure modes and invariants surfaced from the
implementation. Operators deploying cloacina-server should be aware of
them.

### Authentication cache

- The auth cache is an LRU with **256 entries and a 30-second TTL**.
  Key updates (rare) are not visible until the TTL expires.
- A key revoke (`DELETE /v1/auth/keys/{id}`,
  `DELETE /v1/tenants/{tenant_id}/keys/{key_id}`), a logout, a refresh and
  a tenant delete send a revocation notice; every replica clears its
  **entire** cache when it arrives, not just the revoked key. This makes
  revocation take effect on each replica at once but causes a brief spike
  in database validation queries as subsequent requests rewarm the cache.
  A replica whose listener is down refuses the key within the 30-second
  TTL.

### WebSocket tickets

- Tickets issued by `POST /v1/auth/ws-ticket` are **single-use** with
  a 60-second TTL. A client that holds a ticket but disconnects
  without upgrading wastes the ticket; retries require a fresh ticket.
- The `WsTicketStore` is bounded to **1024 unconsumed tickets**. If
  capacity is reached, the ticket nearest to expiry is evicted.
  Rapid `/v1/auth/ws-ticket` calls without consumption can exhaust
  capacity; there is no backpressure signal, just silent eviction.

### Tenant database isolation

The following caveats were **closed by the multi-tenant
abstraction** (T-0579, T-0580, T-0581) — they are described here in
their current resolved state. The earlier "isolation gap" framing has
been removed.

- **Per-tenant runner instances.** Each tenant has its own
  `DefaultRunner` (with its own scheduler loop, executor pool, and
  per-tenant DB pool), held in `TenantRunnerCache` from server start
  until the tenant is deleted.
  Workflow execution lands in the tenant's schema, not in `public`.
- **Per-tenant trigger filtering.** `GET /v1/tenants/{id}/triggers`
  routes through the tenant-scoped `Database` from
  `TenantDatabaseCache`, so the underlying SQL hits
  the tenant's `schedules` table, not a shared global table.
- **Cache eviction on tenant delete**. The
  `DELETE /v1/tenants/{name}` route runs the 4-step teardown
  orchestration (revoke keys → evict runner cache → evict DB cache →
  drop schema); both `TenantRunnerCache` and `TenantDatabaseCache`
  are evicted as part of the teardown. **The "restart the server" workaround
  is no longer required** — subsequent requests to a deleted tenant
  return `404`, not stale-pool errors.
- **Fail-closed `SET search_path`.** Per-tenant connection
  acquisition sets `search_path` strictly to the
  tenant's schema; a failed `SET search_path` is a hard, fail-closed
  error rather than a silent fall-through to `public`. This closes
  the cross-tenant data-leak risk that existed pre-I-0106.

### Request handling

- All routes share one body limit: the package upload limit
  (`--max-package-bytes` / `CLOACINA_MAX_PACKAGE_BYTES`, 100 MiB by
  default) plus 64 KiB for the multipart framing. Package uploads consume
  this; there's no per-route override.
- **No request timeout** is enforced by the server itself; rely on
  OS / reverse-proxy timeouts. Long-running executions block the
  handler thread; `/ready` may stall if computation graphs are
  wedged.
- **Database admin operations are synchronous.** Creating or deleting
  tenants blocks the request handler. Large schemas or slow databases
  can cause client timeouts; there is no async background-task path
  for provisioning.

### Bootstrap key

- At a start with no live platform admin key (unrevoked, unexpired,
  `is_admin = true`) in the database, the server makes a platform
  admin key (or uses `--bootstrap-key` / `CLOACINA_BOOTSTRAP_KEY` if
  supplied) and writes the plaintext to `~/.cloacina/bootstrap-key`
  with mode `0600`, over an older file. **The plaintext is never
  logged.** Capture it from the file; there is no way to retrieve it
  later.
- While a live platform admin key exists, the bootstrap path is
  skipped. Tenant keys do not count.
- Rotate the bootstrap key with `POST /v1/auth/keys` and
  `"platform_admin": true`, then revoke it. The server refuses to
  revoke the last live platform admin key (`409`).

### Signature verification

- The signature of a package comes with the upload, as the `signature`
  field of `POST /v1/tenants/{tenant_id}/workflows`. The server does
  **not** sign packages, only verifies: the publisher signs with its
  own private key (`cloacinactl package pack --sign`, `package publish
  --sign`), and the private key is never sent.
- When `--require-signatures` (or `CLOACINA_REQUIRE_SIGNATURES=true`)
  is set, an upload with no `signature` field is refused with `403
  signature_required`. Without it, an upload with no signature passes.
  A signature that is sent is checked in both cases.
- The signature is checked against the bytes of the same request. The
  signer is looked up in the [trusted keys](#trusted-keys) of the
  tenant in the path first, then in the trusted keys of the server-wide
  org if `--verification-org-id` is set. The first list that holds the
  key, live, decides. With no `--verification-org-id`, each tenant
  trusts only its own keys.
- A signer in neither list → `403 untrusted_signer`. A signer that a
  list holds revoked and none holds live → `403 signer_revoked`. A
  signature for other bytes → `403 package_tampered`. A signature that
  does not verify → `403 invalid_signature`. A field that is no
  detached signature → `400 malformed_signature`.
- The signature of an accepted upload is stored in the tenant's schema
  with the org whose key list held the signer. With
  `--require-signatures`, each package is verified again when the
  server loads it; a revoke of a key does not unload a loaded package.
  See [Require signed packages](../../how-to/service/require-signed-packages/#how-a-package-is-checked-at-load).

### Metrics endpoint

- `/metrics` is **public** — no authentication is enforced. By default
  it is on the API port, so every client that can reach the API can
  read it. Operators who need to restrict access should set
  `--metrics-bind` to move it to a separate address and limit who can
  reach that address (a NetworkPolicy, a firewall rule, or a loopback
  bind with a local scraper).

### Graph supervision

- The graph scheduler restarts crashed accumulator/reactor tasks on
  a **5-second supervision cadence**. If an accumulator crashes
  outside the window, it stays dead until the next check. There is
  no active health check or alerting; the only signal is the
  `paused: true` field returned by `GET /v1/health/graphs/{name}`.

### Unmatched routes

- The fallback handler returns `{"error": "not found"}` as JSON, not
  HTML. Clients that expect HTML error pages need to handle the JSON
  shape.

## See Also

- [CLI Reference](../cli/) — `cloacinactl server start` flags and bootstrap-key behavior.
- [DatabaseAdmin API](../database-admin/) — tenant provisioning internals.
- [Multi-Tenancy Architecture](../../explanation/service/multi-tenancy/) — schema isolation design.
- [WebSocket Protocol](../websocket-protocol/) — real-time WebSocket endpoints and message formats.
- [Reconciler Pipeline](../../explanation/service/reconciler-pipeline/) — how the server loads and unloads packaged workflows.
