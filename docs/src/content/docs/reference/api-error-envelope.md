---
title: "API Error Envelope"
description: "Standardized error response shape, request-ID propagation, full code enumeration by route, and client retry guidance."
sidebar:
  order: 11
---

The server (`cloacina-server`) answers an error on a `/v1/*` route with the `ApiError` envelope. This page gives the shape of the body, each error `code` with its HTTP status, and advice for client retries. The code of the envelope is in `crates/cloacina-server/src/routes/error.rs`.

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
| `invalid_request` | Many routes | The body or the multipart payload is not valid for the route, the package file is empty, or a path ID is not a UUID. The specification gives the cases of each route. |
| `invalid_key_id` | `DELETE /v1/auth/keys/{key_id}`, `DELETE` and `PATCH /v1/tenants/{tenant_id}/keys/{key_id}`, `DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}` | The path parameter is not a UUID. |
| `invalid_account_id` | `DELETE /v1/tenants/{tenant_id}/accounts/{account_id}`, `POST .../accounts/{account_id}/password` | The path parameter is not a UUID. |
| `invalid_expires_at` | `POST /v1/auth/keys`, `POST /v1/tenants/{tenant_id}/keys` | `expires_at` is not an RFC 3339 time, or it is not in the future. |
| `invalid_priority` | `POST .../workflows/{name}/execute`, `POST .../workflows/{name}/instances`, `POST .../workflows/{name}/backfills`, the key routes | A priority or a `max_priority` is outside 0 to 10. |
| `invalid_pagination` | `GET /v1/tenants/{tenant_id}/executions`, `.../triggers`, `.../workflows/{name}/instances`, `.../workflows/{name}/backfills`, `GET /v1/audit`, `GET /v1/tenants/{tenant_id}/audit` | `?limit=` is outside its range (`1` to `1000`; `1` to `200` on the audit routes), or `?offset=` is negative. The message names the bound. |
| `tenant_creation_failed` | `POST /v1/tenants` | The name is not a valid tenant name. Or a PostgreSQL user of this name exists, and this database has no such tenant: see [Tenant roles on a shared PostgreSQL server](../troubleshooting/#a-tenant-create-fails-and-the-tenant-does-not-exist). |
| `tenant_removal_failed` | `DELETE /v1/tenants/{schema_name}` | The name is not a valid tenant name. The server starts no teardown step. |
| `execution_failed` | `POST /v1/tenants/{tenant_id}/workflows/{name}/execute`, `POST .../triggers/{name}/fire` | The tenant runner refused the execution. The message gives the cause. On `fire`: no workflow of the trigger started. |
| `workflow_input_invalid` | `POST .../workflows/{name}/execute` | A declared workflow param is missing, or its top-level type is not the declared type. The message names the fields. |
| `invalid_interval` | `POST .../workflows/{name}/execute` | The context sets `interval_start` or `interval_end`, and they are not two RFC 3339 times with the end after the start. |
| `secret_not_declared` | `POST .../workflows/{name}/execute`, `POST .../workflows/{name}/instances` | The context or the params bind a secret (`{"$secret": "<stored>"}`) under a name that the package does not declare. The server makes no execution and no instance. |
| `invalid_schedule_options` | `POST .../workflows/{name}/instances` | `catchup_policy` or `max_active_runs` has a wrong value, or it has no `cron`. |
| `invalid_instance_name` | `POST .../workflows/{name}/instances` | `instance_name` is empty. |
| `instance_params_invalid` | `POST .../workflows/{name}/instances` | `params` does not match the declared params of the workflow. |
| `invalid_cron` | `POST .../workflows/{name}/instances`, `POST .../workflows/{name}/backfills` | The cron expression or the timezone is not valid. |
| `invalid_backfill` | `POST .../workflows/{name}/backfills`, `POST .../backfills/{id}/retry` | The range, the limit or the cron source of the backfill is not valid. See [Backfills](../http-api/#backfills). |
| `backfill_params_invalid` | `POST .../workflows/{name}/backfills` | `params` is not an object, or it does not match the declared params of the workflow. |
| `upload_failed` | `POST /v1/tenants/{tenant_id}/workflows` | The registry refused the package (for example an invalid manifest or a version that exists). |
| `dirty_package` | `POST /v1/tenants/{tenant_id}/workflows` | The tenant's setting `refuse_dirty_packages` is on, and the package's `[metadata] source` has `dirty = true`: it was packed from a tree with changes that were not committed. The server stores nothing. |
| `build_limits_refused` | `POST /v1/tenants/{tenant_id}/workflows` | The package's `[metadata.build]` asks for more than a cap of the server, or the build's request is above its limit. The message names the value and the cap. The server stores nothing. |
| `python_dependencies_not_locked` | `POST /v1/tenants/{tenant_id}/workflows` | A Python package with dependencies and no `vendor/` folder has no `requirements.lock`, or its lock file fails the checks of the compiler (an option line, a URL or a path, a pin with no `--hash`, a dependency with no pin). The message names the line. The server stores nothing. |
| `malformed_signature` | `POST /v1/tenants/{tenant_id}/workflows` | The file `package.sig` of the archive is not a signature of 64 bytes. |
| `signature_field_removed` | `POST /v1/tenants/{tenant_id}/workflows` | The upload has a `signature` field. A `cloacinactl` before 0.16.0 sends one. Sign the package with `cloacinactl` 0.16.0 or later, which writes the signature into the archive. |
| `version_not_semver` | `POST /v1/tenants/{tenant_id}/workflows` | The version of the package is not a semantic version such as `1.0.0`. The message names the version. |
| `version_from_old_release` | `POST /v1/tenants/{tenant_id}/workflows` | A release before 0.16.0 stored this version of the package. Its number cannot be used again, also not with the same files. Raise the version. |
| `invalid_package_source` | `PUT /v1/tenants/{tenant_id}/package-sources/{name}` | The name, the kind or a field of the source is not valid, for example a URL with a login in it or a `git_https` source with no token. The message names the field, never a credential. |
| `package_source_conflict` | `PUT /v1/tenants/{tenant_id}/package-sources/{name}` | Another source of the same kind has this host, or the tenant has a Python index under another name. |
| `package_source_not_found` | `DELETE /v1/tenants/{tenant_id}/package-sources/{name}` | The tenant has no source of this name. |
| `invalid_public_key` | `POST /v1/tenants/{tenant_id}/trusted-keys` | The PEM is not an Ed25519 public key, or `public_key` is not 64 hexadecimal characters. |
| `trigger_event_invalid` | `POST /v1/tenants/{tenant_id}/triggers/{name}/fire` | `event` does not match the declared pass-through schema of the trigger. |
| `reactor_input_invalid` | `POST /v1/health/reactors/{name}/fire` | An input does not match the declared input interface of the reactor. |
| `empty_inputs` | `POST /v1/health/reactors/{name}/fire` | The mode is `fire_with` and `inputs` is empty. |
| `accumulator_input_invalid` | `POST /v1/health/accumulators/{name}/inject` | The event does not match the declared input interface of the accumulator. |
| `invalid_input` | `POST /v1/health/reactors/{name}/fire`, `POST /v1/health/accumulators/{name}/inject` | The server cannot encode a value to the wire format of the boundary. |
| `invalid_pool_settings` | `PUT /v1/tenants/{tenant_id}/pools/{pool}` | The body is not a valid pool settings object. The message names the field. |
| `invalid_callback` | `GET /v1/auth/callback` | The OpenID Connect (OIDC) callback has no `code` or no `state`. |
| `not_refreshable` | `POST /v1/auth/refresh`, `POST /v1/auth/memberships` | The key is not a login key. Only a key that a login made can be refreshed. Only a key of an OIDC sign-in has memberships. |
| `protocol_version_mismatch` | The `POST /v1/agent/*` routes | The agent sends a `protocol_version` that the server does not support. |
| `agent_version_unsupported` | `POST /v1/agent/register` | The `agent_version` cannot be read, is newer than the server, or is older than the minor release before the server. A server of 0.16 also refuses 0.15. An agent with no `agent_version` counts as `0.12.0`. The server does not register the agent. |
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
| `identity_not_mapped` | `GET /v1/auth/callback` | A valid OIDC identity matches no rule in the tenant allowlist (`CLOACINA_OIDC_MAP`). |
| `signature_required` | `POST /v1/tenants/{tenant_id}/workflows` | The archive has no signature, and the server needs signed packages. Sign the package with `cloacinactl package pack --sign`. |
| `untrusted_signer` | `POST /v1/tenants/{tenant_id}/workflows` | No trusted key of the tenant or of the server-wide verification org (`--verification-org-id`) made the signature, or a file of the package changed after the signature. A key that only another tenant trusts gets the same answer. |
| `signer_revoked` | `POST /v1/tenants/{tenant_id}/workflows` | The key of the signer is a revoked trusted key of the tenant or of the verification org, and neither has it as a live key. |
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
| `workflow_not_loaded` | `POST .../workflows/{name}/execute`, `POST .../triggers/{name}/fire` | A version of the workflow is in service, and the server that got the request could not load it, also after the load it runs at the request: the package was refused at load (see its versions), or the load did not end within 10 seconds. On `fire`: no workflow of the trigger started, and this server could not load those with no pause. |
| `workflow_version_not_found` | `GET .../workflows/{name}/versions/{version}`, `POST .../workflows/{name}/versions/{version}/activate` | The package has no such version. |
| `instance_not_found` | `GET` and `DELETE .../instances/{instance}` | The workflow has no instance with this name. |
| `backfill_not_found` | `GET .../backfills/{id}`, `.../cancel`, `.../retry` | The workflow has no backfill with this ID in this tenant. |
| `execution_not_found` | `GET /v1/tenants/{tenant_id}/executions/{exec_id}` | The schema of the tenant has no execution with this ID. |
| `trigger_not_found` | `GET .../triggers/{name}`, `.../pause`, `.../resume`, `.../fire` | No schedule has this name. On `fire`: the trigger drives no workflow. |
| `graph_not_found` | `GET /v1/health/graphs/{name}` | No loaded graph has this name for the caller. |
| `reactor_not_found` | `POST /v1/health/reactors/{name}/fire`, `GET .../fires`, `GET .../fires/timeseries` | No loaded reactor has this name for the caller. |
| `accumulator_not_found` | `POST /v1/health/accumulators/{name}/inject` | No loaded accumulator has this name for the caller. |
| `reactor_ambiguous` | The reactor routes under `/v1/health/reactors/{name}` | A key with no tenant names a reactor that more than one tenant has, on a server that runs reactors on agents. Use a key of the tenant. |
| `accumulator_ambiguous` | `POST /v1/health/accumulators/{name}/inject` | A key with no tenant names an accumulator that more than one tenant has, on a server that runs reactors on agents. Use a key of the tenant. |
| `agent_not_registered` | `POST /v1/agent/heartbeat`, `.../keys`, `.../result`, `.../undecodable` | The agent ID is not registered. Register again. |
| `delivery_row_not_found` | `POST /v1/agent/undecodable` | No delivery row with this ID is addressed to this agent. |
| `artifact_not_found`, `source_not_found`, `package_not_found` | `GET /v1/agent/artifact/{digest}`, `.../source/{digest}`, `.../python-vendor/{digest}`, `.../providers/{digest}` | No stored object has this digest. |

### 409 Conflict

| Code | Routes | When it occurs |
|---|---|---|
| `tenant_exists` | `POST /v1/tenants` | A tenant with this name exists. The message names the tenant. |
| `tenant_namespace_taken` | `POST /v1/tenants` | A tenant with another name has the Kubernetes namespace of this name. The message names the other tenant and the namespace. |
| `login_changed` | `POST /v1/auth/memberships` | Another request changed the keys of the sign-in at the same time. The server changes nothing. Send the request again with a key of the sign-in that has not expired. |
| `last_platform_admin_key` | `DELETE /v1/auth/keys/{key_id}` | The key is the last live platform admin key. Make another one first. |
| `secret_exists` | `POST /v1/tenants/{tenant_id}/secrets` | The tenant has a secret with this name. |
| `workflow_secret_exists` | `POST /v1/tenants/{tenant_id}/secrets` | The tenants file declares a workflow secret with this name for the tenant. Choose another name. |
| `trusted_key_exists` | `POST /v1/tenants/{tenant_id}/trusted-keys` | The tenant has this key, live or revoked. |
| `pool_has_agents` | `DELETE /v1/tenants/{tenant_id}/pools/{pool}` | The pool has agents. The message says why. |
| `declared_in_tenants_file` | `POST /v1/tenants`, `DELETE /v1/tenants/{schema_name}`, `POST` and `DELETE /v1/tenants/{tenant_id}/limits`, `PATCH /v1/tenants/{tenant_id}/settings`, `PUT` and `DELETE /v1/tenants/{tenant_id}/pools/{pool}`, the writes of `/v1/tenants/{tenant_id}/secrets` | The [tenants file](../http-api/#the-tenants-file) declares the tenant, the pool or the secret. The message names it. Change it in the file. A platform admin key gets this refusal too: the file is the source of truth. |
| `at_capacity` | `POST /v1/tenants/{tenant_id}/fleet/provision` | `desired_count` is at the effective limit. |
| `workflow_paused` | `POST .../workflows/{name}/execute`, `POST .../triggers/{name}/fire` | The workflow is paused. Resume it before you execute it. On `fire`: each workflow of the trigger is paused. |
| `workflow_version_not_built` | `POST .../workflows/{name}/versions/{version}/activate` | The version has no successful build. |
| `version_from_old_release` | `POST .../workflows/{name}/versions/{version}/activate` | A release before 0.16.0 stored this version, and it does not run. Publish the package with a new version number. |
| `package_building` | `DELETE .../workflows/{name}/{version}` | The compiler builds the package version now. The server removes nothing. Delete it when the build ends. |
| `package_in_use` | `DELETE .../workflows/{name}/{version}` | An execution that has not finished runs on this version. The server removes nothing. Retry when the executions finish, or cancel them. |
| `instance_exists` | `POST .../workflows/{name}/instances` | The workflow has an instance with this name. |
| `backfill_has_no_failed_interval` | `POST .../backfills/{id}/retry` | The backfill has no failed interval. |
| `agent_key_not_due` | `POST /v1/agent/key` | The key of the agent is not due for rotation, or a person made it. |
| `agent_id_taken` | `POST /v1/agent/register` | Another tenant or another key holds this agent ID. |

### 413 Payload Too Large

| Code | Routes | When it occurs |
|---|---|---|
| `body_too_large` | Each route that reads a JSON body | The body is larger than the request body limit: `--max-package-bytes` and 64 KiB. The message gives the limit. |
| `package_too_large` | `POST /v1/tenants/{tenant_id}/workflows` | The upload is larger than `--max-package-bytes`. The message gives the size and the limit. |
| `accumulator_event_too_large` | `POST /v1/health/accumulators/{name}/inject` | The event is larger than `--reactor-value-max-bytes`, the limit of one value of a reactor. The message gives the size and the limit. Send a pointer to large data. |

### 429 Too Many Requests

| Code | Routes | When it occurs |
|---|---|---|
| `login_throttled` | `POST /v1/auth/local/login` | Too many login attempts failed. The `Retry-After` header gives the wait in seconds. |

### 500 Internal Server Error

| Code | Routes | When it occurs |
|---|---|---|
| `internal_error` | All routes | The server cannot give a more specific code: for example the tenant database is not available, or the key check has a database error. The `error` field names the operation, never the cause. The server log holds the cause, under the `x-request-id` of the response. |

### 501 Not Implemented

| Code | Routes | When it occurs |
|---|---|---|
| `oidc_disabled` | `GET /v1/auth/oidc/login`, `GET /v1/auth/callback` | The server has no OIDC login: `CLOACINA_OIDC_ISSUER` is not set, or the discovery failed at start. |
| `refresh_unsupported` | `POST /v1/auth/refresh` | The server cannot refresh a login key of this provider. |

### 503 Service Unavailable

| Code | Routes | When it occurs |
|---|---|---|
| `secrets_not_configured` | The `/v1/tenants/{tenant_id}/secrets` routes | `CLOACINA_SECRET_KEK` is not set or is not valid. |
| `accumulator_full` | `POST /v1/health/accumulators/{name}/inject` | The accumulator runs in the server (`--single-trust`), and had no room for the event within 5 seconds. The server did not take the event. |

## Client retry advice

| HTTP status | `code` examples | Retry? |
|---|---|---|
| 400 | `invalid_request`, `invalid_pagination`, `tenant_creation_failed` | **No.** Correct the request first. |
| 413 | `body_too_large`, `package_too_large`, `accumulator_event_too_large` | **No.** Send a smaller body, or ask the operator to raise the limit. |
| 401 | `unauthorized`, `key_expired` | **No.** Get a new key or a new ticket. |
| 403 (role or tenant) | `admin_required`, `tenant_access_denied`, `insufficient_permissions` | **No.** The key does not have the role. Speak to your operator. |
| 403 (signature) | `signature_required`, `untrusted_signer`, `signer_revoked` | **No.** Correct the signature or the trusted keys. A retry fails in the same way. |
| 404 | `*_not_found` | **No.** Make sure that the resource exists at the path, in the correct tenant. |
| 409 | `package_building`, `package_in_use` | **Yes, later.** Retry when the build or the executions end. |
| 429 | `login_throttled` | **Yes, after the `Retry-After` time.** |
| 500 | `internal_error` | **Yes, with exponential backoff.** Start at 500 ms, use a maximum of 30 s, and stop after approximately 5 attempts. Log the `x-request-id` of each attempt. |
| 503 | `secrets_not_configured` | **No.** The operator must set `CLOACINA_SECRET_KEK`. |
| 503 | `accumulator_full` | **Yes, with backoff.** The reactor of the accumulator is behind. |

A WebSocket route refuses a bad upgrade request before the upgrade, with an
ordinary `401` or `403` and this envelope. [WebSocket Protocol](../websocket-protocol/#connection-errors)
gives the refusals and the errors after the upgrade.
