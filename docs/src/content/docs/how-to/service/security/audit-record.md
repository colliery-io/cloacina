---
title: "Read the Audit Record"
description: "Who did what, when, in which tenant: the audit_events table, its actions and fields, and how to read it"
sidebar:
  order: 30
  label: "Audit Record"
---

The server keeps a durable record of the actions on the server: who did what, when, and in which tenant. Each action writes one row to the `audit_events` table after it succeeds. The server also continues to send the structured `tracing` audit events (package signing, tenant removal steps). The table does not replace them.

## Read it

With `cloacinactl`, the key of the profile must be a tenant admin key:

```bash
# The tenant of the profile, newest first
cloacinactl audit list

# Filters
cloacinactl audit list --action package.upload
cloacinactl audit list --actor robin-laptop --since 2026-11-01T00:00:00Z --until 2026-11-08T00:00:00Z
cloacinactl audit list --limit 100 --cursor 4211

# Each tenant and the platform actions (platform admin key)
cloacinactl audit list --all-tenants
```

| Flag | Meaning |
|---|---|
| `--all-tenants` | Read each tenant and the platform actions. Needs a platform admin key. |
| `--action ACTION` | Only the rows with this action, for example `package.upload`. |
| `--actor ACTOR` | Only the rows whose key ID, key name or identity is equal to this value. |
| `--since TIME` | Only the rows at or after this RFC 3339 time. |
| `--until TIME` | Only the rows before this RFC 3339 time. |
| `--limit N` | The maximum number of rows. Default 50. The server gives a maximum of 200. |
| `--cursor ID` | Read the rows that are older than this row ID (the cursor of the page before). |

Over HTTP:

```bash
curl -H "Authorization: Bearer $KEY" \
  "https://cloacina.example/v1/tenants/acme/audit?action=workflow.run&limit=20"
```

For the query fields and the response, see [Audit](../../../../reference/http-api/#audit) in the HTTP API reference.

| Who | Route | Sees |
|---|---|---|
| Tenant admin | `GET /v1/tenants/{tenant_id}/audit` | The rows of its tenant |
| Platform admin | `GET /v1/audit` | Each row. `?tenant=` shows the rows of one tenant. |

A `read` or `write` key cannot read the audit record.

## Fields

| Field | Meaning |
|---|---|
| `id` | Row ID. A larger ID is newer. It is also the cursor for pages. |
| `created_at` | The time that the server wrote the row (RFC 3339, UTC). |
| `tenant_id` | The tenant of the action. `null` for a platform action with no tenant (a global key revoke, a denied platform route). |
| `actor_key_id` | The UUID of the API key that made the request. `server` on a row that the server writes itself (a refused secret). |
| `actor_key_name` | The name of that key. `server` on a row that the server writes itself. |
| `actor_identity` | The person that the server made the key for at login: `oidc:<issuer>:<sub>` or `local:<account_id>`. `null` for a key that a person made by hand. |
| `action` | One of the fixed strings below. |
| `target_kind` | The kind of object of the action: `package`, `workflow`, `trigger`, `instance`, `backfill`, `key`, `tenant`, `secret`, `trusted_key`, `fleet`, `limit`, `pool`, `account`, `reactor`, `accumulator`, `agent`, `session`. |
| `target` | The name or ID of the target. `null` on a `denied` row. |
| `outcome` | `ok`, or `denied` when the authorization refused the request. |
| `detail` | A small JSON object with facts of the action. |

The record never holds a secret value, an API key, a password, a request body or an execution context. A secret action records only the name of the secret.

## Actions

| Action | Route | `target` | `detail` |
|---|---|---|---|
| `package.upload` | `POST /v1/tenants/{t}/workflows` | package id | `package_name`, `version`, `content_hash` (SHA-256), `size_bytes`, `published_by`, `priority_limit` |
| `package.delete` | `DELETE /v1/tenants/{t}/workflows/{name}/{version}` | package name | `version` |
| `package.activate` | `POST /v1/tenants/{t}/workflows/{name}/versions/{version}/activate` | package name | `version`, `package_id` |
| `workflow.pause` | `POST /v1/tenants/{t}/workflows/{name}/pause` | name as given | `package_id` |
| `workflow.resume` | `POST /v1/tenants/{t}/workflows/{name}/resume` | name as given | `package_id` |
| `workflow.run` | `POST /v1/tenants/{t}/workflows/{name}/execute` | workflow name | `execution_id` |
| `trigger.pause` | `POST /v1/tenants/{t}/triggers/{name}/pause` | name as given | `schedule_id` |
| `trigger.resume` | `POST /v1/tenants/{t}/triggers/{name}/resume` | name as given | `schedule_id` |
| `trigger.fire` | `POST /v1/tenants/{t}/triggers/{name}/fire` | trigger name | `execution_ids` |
| `instance.create` | `POST /v1/tenants/{t}/workflows/{name}/instances` | instance name | `workflow`, `schedule_id`; with a priority, `priority_asked`, `priority_given`, and `priority_lowered` when it was held |
| `instance.delete` | `DELETE /v1/tenants/{t}/workflows/{name}/instances/{instance}` | instance name | `workflow` |
| `backfill.create` | `POST /v1/tenants/{t}/workflows/{name}/backfills` | backfill id | `workflow`, `start`, `end`, `intervals`; with a priority, as `instance.create` |
| `backfill.cancel` | `POST /v1/tenants/{t}/workflows/{name}/backfills/{id}/cancel` | backfill id | `workflow`, `was_enabled`, `remaining` |
| `backfill.retry` | `POST /v1/tenants/{t}/workflows/{name}/backfills/{id}/retry` | id of the backfill that is retried | `workflow`, `new_backfill_id`, `intervals` |
| `execution.cancel` | `POST /v1/tenants/{t}/executions/{id}/cancel` | execution id | `cancelled`, `previous_status`, `tasks_cancelled`, `agents_told` |
| `key.create` | `POST /v1/auth/keys`, `POST /v1/tenants/{t}/keys` | key id | `name`, `role`, and `expires_at`, `max_priority` when set |
| `key.revoke` | `DELETE /v1/auth/keys/{id}`, `DELETE /v1/tenants/{t}/keys/{id}` | key id | — |
| `key.update` | `PATCH /v1/tenants/{t}/keys/{id}` | key id | `max_priority` (`null` when cleared) |
| `tenant.create` | `POST /v1/tenants` | tenant name | — |
| `tenant.delete` | `DELETE /v1/tenants/{name}` | tenant name | `revoked_keys` |
| `tenant.removed` | written by the delete itself, in the transaction that drops the schema | tenant name | — |
| `secret.create` | `POST /v1/tenants/{t}/secrets` | secret name | — |
| `secret.rotate` | `PUT /v1/tenants/{t}/secrets/{name}` | secret name | — |
| `secret.delete` | `DELETE /v1/tenants/{t}/secrets/{name}` | secret name | — |
| `trusted_key.add` | `POST /v1/tenants/{t}/trusted-keys` | trusted key id | `fingerprint`, `name` |
| `trusted_key.revoke` | `DELETE /v1/tenants/{t}/trusted-keys/{key_id}` | trusted key id | — |
| `fleet.provision` | `POST /v1/tenants/{t}/fleet/provision` | tenant name | `desired_count` |
| `fleet.deprovision` | `POST /v1/tenants/{t}/fleet/deprovision` | tenant name | `desired_count` |
| `limit.set` | `POST /v1/tenants/{t}/limits` | tenant name | `max_agents` |
| `limit.clear` | `DELETE /v1/tenants/{t}/limits` | tenant name | — |
| `pool.set` | `PUT /v1/tenants/{t}/pools/{pool}` | pool name | `settings` (the names of the settings given, not their values) |
| `pool.delete` | `DELETE /v1/tenants/{t}/pools/{pool}` | pool name | — |
| `account.create` | `POST /v1/tenants/{t}/accounts` | account id | `username`, `role` |
| `account.disable` | `DELETE /v1/tenants/{t}/accounts/{id}` | account id | — |
| `account.password_reset` | `POST /v1/tenants/{t}/accounts/{id}/password` | account id | — |
| `reactor.fire` | `POST /v1/health/reactors/{name}/fire`, and a fire command on `/v1/ws/reactor/{name}` | reactor name | |
| `reactor.pause` | a pause command on `/v1/ws/reactor/{name}` | reactor name | |
| `reactor.resume` | a resume command on `/v1/ws/reactor/{name}` | reactor name | |
| `accumulator.inject` | `POST /v1/health/accumulators/{name}/inject` | accumulator name | |
| `accumulator.connect` | `GET /v1/ws/accumulator/{name}` (the WebSocket connect) | accumulator name | |
| `agent.register` | `POST /v1/agent/register` | | |
| `agent.keys` | `POST /v1/agent/keys` | | |
| `auth.login` | `POST /v1/auth/local/login`, `GET /v1/auth/callback` | the username, or the OIDC subject | `via` (`local` or `oidc`), `role` |
| `auth.logout` | `POST /v1/auth/logout` | | |

The server writes an `auth.login` row with the key that the login made as the actor.

The server writes a `trigger.fire` row when at least one workflow started. It writes a `package.delete` row for each delete that returns `200`. That route also returns `200` when no such package existed. An upload of content that is already registered returns the ID of the package that exists, and writes a new `package.upload` row.

### Refused secrets

A task reads only the secrets that its package declares. When the server refuses a secret to a task, it writes a row with no route:

| Action | `actor_key_id`, `actor_key_name` | `target_kind`, `target` | `outcome` | `detail` |
|---|---|---|---|---|
| `secret.refused` | `server` | `secret`, the secret name | `denied` | `package`, `version`, `task`, `workflow_execution_id`, `task_execution_id`, `path` (`fleet`: not sent to an agent; `in_process`: refused in the server process), `reason` |

The row names the secret, never its value. A task on an agent can ask for a name that the work packet does not have. The agent refuses that name. The refusal is in the error of the task and in the log of the agent, not in the audit record.

### Packages refused after a revoke

With `--require-signatures`, a tenant can revoke a trusted key. If that key made the only valid signature of a package, each replica unloads the package, and the server refuses that version (see [Package signing](../package-signing/#manage-a-tenants-trusted-keys-on-a-server)). The replica that refused the version writes one row:

| Action | `actor_key_id`, `actor_key_name` | `target_kind`, `target` | `outcome` | `detail` |
|---|---|---|---|---|
| `package.signer_revoked` | `server` | `package`, the package id | `denied` | `package`, `version`, `fingerprint` (of the revoked key), `code` (`revoked_signer` or `untrusted_signer`), `cancelled_runs` |

### Held priorities

The given priority of a package or a schedule can change after its last execution. Then the next execution writes a row with no route. The server writes it one time for each change, at the execution start that changed the stored value, on any server:

| Action | `actor_key_id`, `actor_key_name` | `actor_identity` | `target_kind`, `target` | `outcome` | `detail` |
|---|---|---|---|---|---|
| `priority.held` | `server` | who published the package or created the schedule (`key:<id>`, `oidc:<issuer>:<sub>`, `local:<account_id>`) | `package` and the package name, or `schedule` and the schedule id | `ok` | `workflow`, `set_by`, `set_by_role`, `priority_asked`, `priority_given`, `priority_lowered` |

### Denied requests

The authorization can refuse a request on one of the routes above: a wrong tenant, a role that is too low, or a route for platform admins only. Then the server writes a row with these values:

- the same `action`,
- `outcome` `denied`,
- no `target`,
- a `detail` with the `reason` (`tenant_access_denied`, `insufficient_role`, `platform_admin_required`) and the URL `path`.

`tenant_id` is the tenant in the path. So a tenant admin sees the attempts on its tenant.

The server does not record these requests: a denied read, a request with no valid key (`401`), and a request that passed the authorization and then failed (`404`, `409`, `500`).

## Who uploaded a package

`GET /v1/tenants/{t}/workflows` and `GET /v1/tenants/{t}/workflows/{name}` return `uploaded_by`. Its value is the `actor_identity` of the first `package.upload` row of that package. If the key has no identity, the value is the key name. The server reads it from the audit record, and does not keep it on the package. It is `null` for a package that a client uploaded before the audit record existed.

## Where the rows are

`audit_events` is in the admin schema (`public`), and has a tenant column, like `api_keys`. It is not in the schema of each tenant, for three reasons:

- A tenant delete drops the schema of the tenant. The audit rows of the tenant, and the row of the delete, must stay after the delete.
- Platform actions (a tenant create, a global key) have no tenant schema.
- The platform admin reads one table, not one table for each tenant.

So the platform admin can read the rows of a deleted tenant with `GET /v1/audit?tenant=<name>`.

The name of a tenant identifies it. So a new tenant with the name of a removed tenant can find the old rows. To prevent this, the delete writes one `tenant.removed` row in the transaction that drops the schema. The `tenant_id` of the row is the name, and the actor is `tenant-removal`. `GET /v1/tenants/{t}/audit` and `uploaded_by` read only the rows after the newest `tenant.removed` row of the tenant. The `tenant.delete` row of the route has no tenant (it is a platform row), so only `GET /v1/audit` shows it.

## Failed writes

The server writes an audit row after the action. If the write fails, the request continues to succeed. The server logs a warning, and counts the failure in `cloacina_audit_write_errors_total`. Set an alert on each increase of that counter: each increase is an action with no audit row.

## Retention

The server does not delete audit rows. The [run history retention job](../../production-deployment/#run-history-retention) does not read `audit_events`, and `--run-history-retention-days` has no effect on it. The server keeps the rows permanently. Plan the disk space: one row for each action above, each of a few hundred bytes.
