---
title: "API Error Envelope"
description: "Standardized error response shape, request-ID propagation, full code enumeration by route, and client retry guidance."
sidebar:
  order: 11
---

The server (`cloacina-server`) answers an error on a `/v1/*` route with the `ApiError` envelope. This page gives:

- The shape of the response body.
- The `x-request-id` header, which connects a response to the server log.
- Each error `code` that the routes send, its HTTP status, and when it occurs.
- Advice for client retries.

The code of the envelope is in `crates/cloacina-server/src/routes/error.rs`.

## Envelope shape

An error response of a route handler has this JSON body:

```json
{
  "error": "human-readable message",
  "code": "machine_readable_code"
}
```

The two fields are always present. `error` is a message for a person. `code` is a stable value for a client to match. The HTTP status gives the class of the error (4xx or 5xx). `code` gives the error in that class.

A route that reads a JSON body answers a body that it cannot read in the envelope:

- Bad JSON, a value of the wrong type, a missing field, or no JSON content type: `400`. The code is `invalid_request`. `PUT /v1/tenants/{tenant_id}/pools/{pool}` sends `invalid_pool_settings`.
- A body over the request body limit: `413 body_too_large`. A package upload over the limit gets `413 package_too_large`.

## Request correlation: `x-request-id`

The outermost middleware (`request_id_middleware`) adds an `x-request-id` header to each response. This includes successful responses, `/health`, `/ready`, `/metrics` and every `/v1/*` route. The server log has the same ID as the `request_id` field of each line of that request.

The server makes a new UUID for each request. It does not read an `x-request-id` header that the client sends.

**Client advice:** Keep the `x-request-id` header of each non-2xx response. Only this ID connects a failure on the client to the lines in the server log.

## Error code catalog

The tables group the codes by HTTP status. A client can match `code` to retry or recover. A client can also use only the HTTP status.

### 400 Bad Request

| Code | Routes | When it occurs |
|---|---|---|
| `invalid_request` | Many routes | The body or the multipart payload is not valid for the route (bad JSON, a value of the wrong type, a missing field, or no JSON content type), the package file is empty, or a path ID is not a UUID (an execution, a task or a backfill). On the key routes: a key request with no name or role, a platform admin key with a role other than `admin`, or a tenant key with `platform_admin`. On the trusted-key route: not exactly one key field, or a name longer than 255 bytes. On the audit routes: `since` or `until` is not an RFC 3339 time. |
| `invalid_key_id` | `DELETE /v1/auth/keys/{key_id}`, `DELETE` and `PATCH /v1/tenants/{tenant_id}/keys/{key_id}`, `DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}` | The path parameter is not a UUID. |
| `invalid_account_id` | `DELETE /v1/tenants/{tenant_id}/accounts/{account_id}`, `POST .../accounts/{account_id}/password` | The path parameter is not a UUID. |
| `invalid_expires_at` | `POST /v1/auth/keys`, `POST /v1/tenants/{tenant_id}/keys` | `expires_at` is not an RFC 3339 time, or it is not in the future. |
| `invalid_priority` | `POST .../workflows/{name}/execute`, `POST .../workflows/{name}/instances`, `POST .../workflows/{name}/backfills`, the key routes | A priority or a `max_priority` is outside 0 to 10. |
| `invalid_pagination` | `GET /v1/tenants/{tenant_id}/executions`, `.../triggers`, `.../workflows/{name}/instances`, `.../workflows/{name}/backfills`, `GET /v1/audit`, `GET /v1/tenants/{tenant_id}/audit` | `?limit=` is outside its range (`1` to `1000`; `1` to `200` on the audit routes), or `?offset=` is negative. The message names the bound. |
| `tenant_creation_failed` | `POST /v1/tenants` | The name is not a valid tenant name. A name that exists gets `409 tenant_exists`. A database failure gets `500 internal_error`. |
| `tenant_removal_failed` | `DELETE /v1/tenants/{schema_name}` | The name is not a valid tenant name. The server starts no teardown step. A failed step gets `500 internal_error`. A retry continues from the failed step, because each step is idempotent. |
| `execution_failed` | `POST /v1/tenants/{tenant_id}/workflows/{name}/execute` | The tenant runner refused the execution. The message gives the cause. |
| `workflow_input_invalid` | `POST .../workflows/{name}/execute` | A declared workflow param is missing, or its top-level type is not the declared type. The message names the fields. (CLOACI-T-0757) |
| `invalid_interval` | `POST .../workflows/{name}/execute` | The context sets `interval_start` or `interval_end`, and they are not two RFC 3339 times with the end after the start. |
| `secret_not_declared` | `POST .../workflows/{name}/execute`, `POST .../workflows/{name}/instances` | The context or the params bind a secret (`{"$secret": "<stored>"}`) under a name that the package of the workflow does not declare. The message names the binding and the package, and shows how to declare it. The server makes no execution and no instance. (CLOACINA-T-1134) |
| `invalid_schedule_options` | `POST .../workflows/{name}/instances` | `catchup_policy` or `max_active_runs` has a wrong value, or it has no `cron`. |
| `invalid_instance_name` | `POST .../workflows/{name}/instances` | `instance_name` is empty. |
| `instance_params_invalid` | `POST .../workflows/{name}/instances` | `params` does not match the declared params of the workflow. |
| `invalid_cron` | `POST .../workflows/{name}/instances`, `POST .../workflows/{name}/backfills` | The cron expression or the timezone is not valid. |
| `invalid_backfill` | `POST .../workflows/{name}/backfills`, `POST .../backfills/{id}/retry` | The range, the limit or the cron source of the backfill is not valid. See [Backfills](../http-api/#backfills). |
| `backfill_params_invalid` | `POST .../workflows/{name}/backfills` | `params` is not an object, or it does not match the declared params of the workflow. |
| `upload_failed` | `POST /v1/tenants/{tenant_id}/workflows` | The registry refused the package (for example an invalid manifest or a version that exists). |
| `python_dependencies_not_locked` | `POST /v1/tenants/{tenant_id}/workflows` | A Python package declares dependencies in `pyproject.toml` and has no `vendor/` folder. It has no `requirements.lock`, or its lock file fails the checks of the compiler: an option line, a URL or a path, a pin with no `--hash`, or a dependency with no pin. The message names the lock file or the line, and the command that writes the lock (`cloacinactl package build`). The server stores nothing. `cloacinactl package validate` and the compiler do the same checks. (CLOACINA-T-1097) |
| `malformed_signature` | `POST /v1/tenants/{tenant_id}/workflows` | The `signature` field of the upload is not a detached signature, it is larger than 16 KiB, or it names a version or an algorithm that the server does not know. |
| `invalid_public_key` | `POST /v1/tenants/{tenant_id}/trusted-keys` | The PEM is not an Ed25519 public key, or `public_key` is not 64 hexadecimal characters. |
| `trigger_event_invalid` | `POST /v1/tenants/{tenant_id}/triggers/{name}/fire` | `event` does not match the declared pass-through schema of the trigger. |
| `reactor_input_invalid` | `POST /v1/health/reactors/{name}/fire` | An input does not match the declared input interface of the reactor. (CLOACI-T-0758) |
| `empty_inputs` | `POST /v1/health/reactors/{name}/fire` | The mode is `fire_with` and `inputs` is empty. |
| `accumulator_input_invalid` | `POST /v1/health/accumulators/{name}/inject` | The event does not match the declared input interface of the accumulator. (CLOACI-T-0759) |
| `invalid_input` | `POST /v1/health/reactors/{name}/fire`, `POST /v1/health/accumulators/{name}/inject` | The server cannot encode a value to the wire format of the boundary. |
| `invalid_pool_settings` | `PUT /v1/tenants/{tenant_id}/pools/{pool}` | The body is not a valid pool settings object. The message names the field. |
| `invalid_callback` | `GET /v1/auth/callback` | The OpenID Connect (OIDC) callback has no `code` or no `state`. |
| `not_refreshable` | `POST /v1/auth/refresh` | The key is not a login key. Only a key that a login made can be refreshed. |
| `protocol_version_mismatch` | The `POST /v1/agent/*` routes | The agent sends a `protocol_version` that the server does not support. |
| `agent_version_unsupported` | `POST /v1/agent/register` | The `agent_version` cannot be read, is newer than the server, or is older than the minor release before the server. An agent with no `agent_version` counts as `0.12.0`. The server does not register the agent. |
| `invalid_task_execution_id` | `POST /v1/agent/result` | `task_execution_id` is not a UUID. |
| `not_a_work_packet` | `POST /v1/agent/undecodable` | The delivery row holds no work packet. |
| `platform_required` | `GET /v1/agent/python-vendor/{digest}` | The request has no `?platform=`. |

### 401 Unauthorized

| Code | Routes | When it occurs |
|---|---|---|
| `unauthorized` | Each route that needs a key | The `Authorization` header is missing or not `Bearer`, the API key is not valid or is revoked, or a WebSocket ticket is missing, used or expired. |
| `key_expired` | Each route that needs a key | The `expires_at` of the API key has passed. |

A database error during the key check gives `500 internal_error`, not `401`.

### 403 Forbidden

| Code | Routes | When it occurs |
|---|---|---|
| `admin_required` | The platform routes, for example `POST /v1/tenants`, `GET /v1/tenants`, `DELETE /v1/tenants/{schema_name}`, the `/v1/auth/keys` routes, `GET /v1/audit`, `GET /v1/compiler/status`, `POST` and `DELETE .../limits`, `PUT` and `DELETE .../pools/{pool}` | The key is not a platform admin key (`is_admin = true`). |
| `tenant_access_denied` | Each `/v1/tenants/{tenant_id}/*` route; the agent and delivery routes | The key is not a key of the tenant in the path, and it is not a platform admin key. On the agent and delivery routes: the key has no tenant. |
| `insufficient_permissions` | Each route that needs a key | The role of the key does not hold the permission of the route. |
| `authz_unclassified` | Any `/v1/*` route | The route has no row in the authorization table. The server does not start with such a route, so a client does not see this code in normal use. |
| `priority_above_limit` | The key routes | `max_priority` is a higher priority than the highest priority that the caller may set. |
| `identity_not_mapped` | `GET /v1/auth/callback` | A valid OIDC identity matches no rule in the tenant allowlist (`CLOACINA_OIDC_MAP`). (CLOACI-I-0118) |
| `signature_required` | `POST /v1/tenants/{tenant_id}/workflows` | The upload has no `signature` field, and the server needs signed packages. Sign the package and send its signature. |
| `untrusted_signer` | `POST /v1/tenants/{tenant_id}/workflows` | The tenant does not know the key of the signer, and the server-wide verification org (`--verification-org-id`) does not know it. A key that only another tenant trusts gets the same answer. |
| `signer_revoked` | `POST /v1/tenants/{tenant_id}/workflows` | The key of the signer is a revoked trusted key of the tenant or of the verification org, and neither has it as a live key. |
| `invalid_signature` | `POST /v1/tenants/{tenant_id}/workflows` | The cryptographic check of the signature against the trusted key failed. |
| `package_tampered` | `POST /v1/tenants/{tenant_id}/workflows` | The uploaded bytes do not match the hash that the signature is for. |
| `signature_verification_error` | `POST /v1/tenants/{tenant_id}/workflows` | Another verification failure, for example a failed key lookup. The message gives the cause. |
| `endpoint_access_denied` | `GET /v1/ws/accumulator/{name}`, `GET /v1/ws/reactor/{name}` | The authorization policy of the accumulator or the reactor does not allow the key. |
| `recipient_access_denied` | `GET /v1/ws/delivery/{recipient}` | The key may not open this delivery recipient. |
| `accumulator_access_denied` | `POST /v1/health/accumulators/{name}/inject` | The authorization policy of the accumulator does not allow the key. |
| `reactor_op_denied` | `POST /v1/health/reactors/{name}/fire` | The authorization policy of the reactor does not allow this operation for the key. |
| `agent_no_tenant` | `POST /v1/agent/register` | The key has no tenant. |
| `agent_access_denied` | `POST /v1/agent/heartbeat`, `.../keys`, `.../result`, `.../undecodable` | Another key holds the agent. |

### 404 Not Found

| Code | Routes | When it occurs |
|---|---|---|
| `not_found` | Any path with no route | No route matches the request. |
| `key_not_found` | `DELETE /v1/auth/keys/{key_id}`, `DELETE` and `PATCH /v1/tenants/{tenant_id}/keys/{key_id}` | No live key has this ID (in this tenant, on the tenant routes). |
| `account_not_found` | `DELETE .../accounts/{account_id}`, `POST .../accounts/{account_id}/password` | The tenant has no account with this ID. |
| `secret_not_found` | `GET`, `PUT` and `DELETE .../secrets/{name}` | The tenant has no secret with this name. |
| `trusted_key_not_found` | `DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}` | The tenant has no trusted key with this ID. The ID of a key of another tenant gives the same answer. |
| `pool_not_found` | `GET` and `DELETE .../pools/{pool}` | The tenant has no agent pool with this name. |
| `workflow_not_found` | `GET .../workflows/{name}`, `.../source`, `.../versions`, `.../pause`, `.../resume`, `.../execute`, `DELETE .../workflows/{name}/{version}` | The tenant registry has no entry for `name`, or for `name` and `version` on a delete. |
| `workflow_version_not_found` | `POST .../workflows/{name}/versions/{version}/activate` | The package has no such version. |
| `instance_not_found` | `GET` and `DELETE .../instances/{instance}` | The workflow has no instance with this name. |
| `backfill_not_found` | `GET .../backfills/{id}`, `.../cancel`, `.../retry` | The workflow has no backfill with this ID in this tenant. |
| `execution_not_found` | `GET /v1/tenants/{tenant_id}/executions/{exec_id}` | The schema of the tenant has no execution with this ID. |
| `trigger_not_found` | `GET .../triggers/{name}`, `.../pause`, `.../resume`, `.../fire` | No schedule has this name. On `fire`: the trigger drives no workflow. |
| `graph_not_found` | `GET /v1/health/graphs/{name}` | No loaded graph has this name for the caller. |
| `reactor_not_found` | `POST /v1/health/reactors/{name}/fire`, `GET .../fires`, `GET .../fires/timeseries` | No loaded reactor has this name for the caller. |
| `accumulator_not_found` | `POST /v1/health/accumulators/{name}/inject` | No loaded accumulator has this name for the caller. |
| `agent_not_registered` | `POST /v1/agent/heartbeat`, `.../keys`, `.../result`, `.../undecodable` | The agent ID is not registered. Register again. |
| `delivery_row_not_found` | `POST /v1/agent/undecodable` | No delivery row with this ID is addressed to this agent. |
| `artifact_not_found`, `source_not_found`, `package_not_found` | `GET /v1/agent/artifact/{digest}`, `.../source/{digest}`, `.../python-vendor/{digest}`, `.../providers/{digest}` | No stored object has this digest. |

### 409 Conflict

| Code | Routes | When it occurs |
|---|---|---|
| `tenant_exists` | `POST /v1/tenants` | A tenant with this name exists. The message names the tenant. |
| `tenant_namespace_taken` | `POST /v1/tenants` | A tenant with another name has the Kubernetes namespace of this name. The message names the other tenant and the namespace. (CLOACINA-T-1070) |
| `last_platform_admin_key` | `DELETE /v1/auth/keys/{key_id}` | The key is the last live platform admin key. Make another one first. |
| `secret_exists` | `POST /v1/tenants/{tenant_id}/secrets` | The tenant has a secret with this name. |
| `trusted_key_exists` | `POST /v1/tenants/{tenant_id}/trusted-keys` | The tenant has this key, live or revoked. |
| `pool_has_agents` | `DELETE /v1/tenants/{tenant_id}/pools/{pool}` | The pool has agents. The message says why. |
| `at_capacity` | `POST /v1/tenants/{tenant_id}/fleet/provision` | `desired_count` is at the effective limit. |
| `workflow_paused` | `POST .../workflows/{name}/execute` | The workflow or its schedule is paused. Resume it before you execute it. (CLOACI-T-0749) |
| `workflow_version_not_built` | `POST .../workflows/{name}/versions/{version}/activate` | The version has no successful build. |
| `package_building` | `DELETE .../workflows/{name}/{version}` | The compiler builds the package version now. The server removes nothing. Delete it when the build ends. |
| `package_in_use` | `DELETE .../workflows/{name}/{version}` | An execution that has not finished (not `Completed`, `Failed` or `Cancelled`) is pinned to this version, and its next tasks need the row and the artifacts of the version. The server removes nothing. The message names the version and the number of executions. Retry when they finish, or cancel them. (CLOACINA-T-1098) |
| `instance_exists` | `POST .../workflows/{name}/instances` | The workflow has an instance with this name. |
| `backfill_has_no_failed_interval` | `POST .../backfills/{id}/retry` | The backfill has no failed interval. |
| `agent_id_taken` | `POST /v1/agent/register` | Another tenant or another key holds this agent ID. |

### 413 Payload Too Large

| Code | Routes | When it occurs |
|---|---|---|
| `body_too_large` | Each route that reads a JSON body | The body is larger than the request body limit: `--max-package-bytes` and 64 KiB. The message gives the limit. |
| `package_too_large` | `POST /v1/tenants/{tenant_id}/workflows` | The upload is larger than `--max-package-bytes`. The message gives the size and the limit. |

### 429 Too Many Requests

| Code | Routes | When it occurs |
|---|---|---|
| `login_throttled` | `POST /v1/auth/local/login` | Too many login attempts failed. The `Retry-After` header gives the wait in seconds. |

### 500 Internal Server Error

| Code | Routes | When it occurs |
|---|---|---|
| `internal_error` | All routes | The server cannot give a more specific code: for example the tenant database is not available, the registry has an I/O error, or the key check has a database error. The `error` field holds a fixed text that names the operation. It never holds the text of the cause. The server log holds the cause, under the `request_id` of the `x-request-id` response header. |

### 501 Not Implemented

| Code | Routes | When it occurs |
|---|---|---|
| `oidc_disabled` | `GET /v1/auth/oidc/login`, `GET /v1/auth/callback` | The server has no OIDC login: `CLOACINA_OIDC_ISSUER` is not set, or the discovery failed at start. (CLOACI-I-0118) |
| `refresh_unsupported` | `POST /v1/auth/refresh` | The server cannot refresh a login key of this provider. |

### 503 Service Unavailable

| Code | Routes | When it occurs |
|---|---|---|
| `secrets_not_configured` | The `/v1/tenants/{tenant_id}/secrets` routes | `CLOACINA_SECRET_KEK` is not set or is not valid. |

## Client retry advice

| HTTP status | `code` examples | Retry? |
|---|---|---|
| 400 | `invalid_request`, `invalid_pagination`, `tenant_creation_failed` | **No.** Correct the request first. |
| 413 | `body_too_large`, `package_too_large` | **No.** Send a smaller body, or ask the operator to raise the limit. |
| 401 | `unauthorized`, `key_expired` | **No.** Get a new key or a new ticket. |
| 403 (role or tenant) | `admin_required`, `tenant_access_denied`, `insufficient_permissions` | **No.** The key does not have the role. Speak to your operator. |
| 403 (signature) | `signature_required`, `invalid_signature`, `untrusted_signer`, `signer_revoked`, `package_tampered` | **No.** Correct the signature or the trusted keys. A retry fails in the same way. |
| 403 | `signature_verification_error` | **Yes, with backoff,** when the message names a lookup or database failure. |
| 404 | `*_not_found` | **No.** Make sure that the resource exists at the path, in the correct tenant. |
| 409 | `package_building`, `package_in_use` | **Yes, later.** Retry when the build or the executions end. |
| 429 | `login_throttled` | **Yes, after the `Retry-After` time.** |
| 500 | `internal_error` | **Yes, with exponential backoff.** Start at 500 ms, use a maximum of 30 s, and stop after approximately 5 attempts. Log the `x-request-id` of each attempt. |
| 503 | `secrets_not_configured` | **No.** The operator must set `CLOACINA_SECRET_KEK`. |

## WebSocket upgrade failures

The WebSocket routes (`/v1/ws/accumulator/{name}`, `/v1/ws/reactor/{name}`, `/v1/ws/delivery/{recipient}`) refuse a bad upgrade request **before** the upgrade, with an ordinary HTTP `401` or `403` and the envelope above. After the upgrade, the server sends errors inside the WebSocket stream. See [WebSocket Protocol](../websocket-protocol/) for that shape.

The server counts each refused upgrade in the `cloacina_ws_auth_failures_total` metric, with a `reason` label. The `reason` is not in the response body.

| `reason` label | Response | Cause |
|---|---|---|
| `invalid_key` | `401 unauthorized` (or `401 key_expired`) | The bearer API key is not valid. |
| `ticket_expired` | `401 unauthorized` | The ticket of `?token=` is used, expired or not known. |
| `not_authorized` | `401 unauthorized` | The request has no bearer key and no ticket. |
| `not_authorized` | `403` | The role of the key does not hold the permission of the route. |
| `tenant_mismatch` | `403 endpoint_access_denied` | The authorization policy of the accumulator or the reactor does not allow the key. |

## See also

- [HTTP API Reference](../http-api/): the routes. Their error responses use this envelope.
- [WebSocket Protocol](../websocket-protocol/): the frame format and the errors after the upgrade.
- [CLI Reference](../cli/): the exit codes of `cloacinactl` for these HTTP statuses (1 for a user error, 2 for a network error, 3 for not found, 4 for an auth failure, 5 for another refusal of the server).
- [Metrics Catalog](../metrics-catalog/): `cloacina_api_requests_total{status=…}` gives the rate of each HTTP status.
