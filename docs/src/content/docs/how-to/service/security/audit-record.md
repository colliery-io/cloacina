---
title: "Read the Audit Record"
description: "Who did what, when, in which tenant: the audit_events table, its actions and fields, and how to read it"
sidebar:
  order: 30
  label: "Audit Record"
---

The server keeps a durable record of the actions on the server: who did what, when, and in which tenant. Each action writes one row to the `audit_events` table after it succeeds. The server also sends the structured `tracing` audit events.

## Read it

A tenant admin key reads the rows of its tenant. A platform admin key reads each row. A `read` or `write` key cannot read the audit record.

```bash
cloacinactl audit list
cloacinactl audit list --action package.upload --since 2026-11-01T00:00:00Z
cloacinactl audit list --all-tenants   # platform admin key
```

The command takes `--actor`, `--until`, `--limit` (default 50, maximum 200) and `--cursor` (the row ID of the page before). See [`cloacinactl audit list`](../../../../reference/cloacinactl-flags/#cloacinactl-audit-list). Over HTTP, a tenant admin reads `GET /v1/tenants/{tenant_id}/audit`, and a platform admin reads `GET /v1/audit` (`?tenant=` for one tenant). See [Audit](../../../../reference/http-api/#audit).

## Fields

| Field | Meaning |
|---|---|
| `id` | Row ID. A larger ID is newer. It is also the cursor for pages. |
| `created_at` | The time that the server wrote the row (RFC 3339, UTC). |
| `tenant_id` | The tenant of the action. `null` for a platform action with no tenant. |
| `actor_key_id`, `actor_key_name` | The API key that made the request. `server` on a row that the server writes itself. |
| `actor_identity` | The person that the server made the key for at login: `oidc:<issuer>:<sub>` or `local:<account_id>`. `null` for a key that a person made by hand. |
| `action` | One of the fixed strings below. |
| `target_kind` | The kind of object of the action: `package`, `workflow`, `trigger`, `instance`, `backfill`, `key`, `tenant`, `secret`, `trusted_key`, `fleet`, `limit`, `pool`, `account`, `reactor`, `accumulator`, `agent`, `session`. |
| `target` | The name or ID of the target. `null` when the authorization refused the request. |
| `outcome` | `ok`, or `denied` when the server refused the request. |
| `detail` | A small JSON object with facts of the action. |

The record never holds a secret value, an API key, a password, a request body or an execution context.

## Actions

The route of each action is in [Authorization](../../../../reference/authorization/).

| Action | `target` | `detail` |
|---|---|---|
| `package.upload` | package id | `package_name`, `version`, `content_hash` (SHA-256), `size_bytes`, `published_by`, `priority_limit`, and `signer_fingerprint`, `signer_trusted_by_org` when signed |
| `package.delete` | package name | `version` |
| `package.activate` | package name | `version`, `package_id` |
| `workflow.pause` | name as given | `package_id` |
| `workflow.resume` | name as given | `package_id` |
| `workflow.run` | workflow name | `execution_id`, `priority_asked`, `priority_given`; when the server held the priority, `priority_lowered` and `priority_notice` |
| `trigger.pause` | name as given | `schedule_id` |
| `trigger.resume` | name as given | `schedule_id` |
| `trigger.fire` | trigger name | `execution_ids`; when the limit of the tenant held an execution, `priority_lowered`, and `priority_notices` with the sentence for each workflow |
| `instance.create` | instance name | `workflow`, `schedule_id`; with a priority, `priority_asked`, `priority_given`, and `priority_lowered` and `priority_notice` when it was held |
| `instance.delete` | instance name | `workflow` |
| `backfill.create` | backfill id | `workflow`, `start`, `end`, `intervals`; with a priority, as `instance.create` |
| `backfill.cancel` | backfill id | `workflow`, `was_enabled`, `remaining` |
| `backfill.retry` | id of the backfill that is retried | `workflow`, `new_backfill_id`, `intervals` |
| `execution.cancel` | execution id | `cancelled`, `previous_status`, `tasks_cancelled`, `agents_told` |
| `key.create` | key id | `name`, `role`, and `expires_at`, `max_priority` when set |
| `key.revoke` | key id | — |
| `key.update` | key id | `max_priority` (`null` when cleared) |
| `tenant.create` | tenant name | — (see below for a tenant of the tenants file) |
| `tenant.delete` | tenant name | `revoked_keys` |
| `tenant.adopt` | tenant name | `fields` (see below) |
| `tenant.update` | tenant name | `fields` (see below) |
| `tenant.undeclare` | tenant name | `pool` (see below) |
| `tenant.removed` | tenant name | — (see below) |
| `settings.set` | tenant name | each setting that the request set, with its new value (`refuse_dirty_packages`) |
| `package_source.set` | source name | `kind`, `has_credential` (never the credential) |
| `package_source.delete` | source name | — |
| `secret.create` | secret name | — |
| `secret.rotate` | secret name | — |
| `secret.delete` | secret name | — |
| `secret.refused` | secret name | see below |
| `trusted_key.add` | trusted key id | `fingerprint`, `name` |
| `trusted_key.revoke` | trusted key id | — |
| `fleet.provision` | tenant name | `desired_count` |
| `fleet.deprovision` | tenant name | `desired_count` |
| `limit.set` | tenant name | `max_agents` |
| `limit.clear` | tenant name | — |
| `priority_limit.set` | tenant name | `max_priority` |
| `priority_limit.clear` | tenant name | — |
| `pool.set` | pool name | `settings` (the names of the settings given, not their values) |
| `pool.delete` | pool name | — |
| `account.create` | account id | `username`, `role` |
| `account.disable` | account id | — |
| `account.password_reset` | account id | — |
| `reactor.fire` | reactor name | the fire route, or a fire command on `/v1/ws/reactor/{name}` |
| `reactor.pause` | reactor name | a pause command on `/v1/ws/reactor/{name}` |
| `reactor.resume` | reactor name | a resume command on `/v1/ws/reactor/{name}` |
| `accumulator.inject` | accumulator name | |
| `accumulator.connect` | accumulator name | the WebSocket connect |
| `agent.register` | | |
| `agent.keys` | | |
| `agent.key_renew` | | the actor is the old key |
| `auth.login` | the username, or the OIDC subject | `via` (`local` or `oidc`), `role`; the actor is the key that the login made |
| `auth.logout` | | |
| `package.signer_revoked` | package id | see below |
| `package.revoked_runs_cancelled` | package id | see below |
| `priority.held` | package name or schedule id | see below |

The server writes a `trigger.fire` row when at least one workflow started. It writes a `package.delete` row for each delete that returns `200`, also when no such package existed. An upload of content that is already registered writes a new `package.upload` row.

### Rows that the server writes itself

These rows have the actor `server` and no route:

- **`secret.refused`** (`denied`): the server refused a secret that the package of a task does not declare. `detail` has `package`, `version`, `task`, `workflow_execution_id`, `task_execution_id`, `path` (`fleet` or `in_process`) and `reason`. An agent that refuses a name writes no row.
- **`package.signer_revoked`** (`denied`): with `--require-signatures`, a revoke of a trusted key made the server refuse a package version (see [Require signed packages](../../require-signed-packages/#how-the-server-checks-a-package-at-load)). The replica that refused it writes one row. `detail` has `package`, `version`, `fingerprint`, `code` (`revoked_signer` or `untrusted_signer`) and `cancelled_runs`. `cancelled_runs` is `null` when the cancel of the executions failed: they are open, and the server tries again on its next pass.
- **`package.revoked_runs_cancelled`** (`ok`): the server cancelled executions of a package version after a revoke, and the row of the refusal does not count them. This occurs after a cancel that failed, and when a second replica cancels executions. `detail` has the same fields as `package.signer_revoked`.
- **`priority.held`** (`ok`): the given priority of a package or a schedule changed after its last execution. The next execution start writes one row for each change. `actor_identity` is who published the package or created the schedule (`key:<id>`, `oidc:<issuer>:<sub>` or `local:<account_id>`). `detail` has `workflow`, `set_by`, `set_by_role`, `priority_asked`, `priority_given`, `priority_lowered` and `tenant_limit`, the limit of the tenant (0 is no limit).

- **`tenant.create`**, **`tenant.adopt`**, **`tenant.update`** (`ok`): the
  apply of the [tenants file](../../../../reference/http-api/#the-tenants-file)
  made a tenant, adopted a tenant that exists, or changed a declared tenant.
  `detail` has `fields`: the names of the fields that changed
  (`max_agents`, `refuse_dirty_packages`, `max_priority`, `pools.<pool>` for a new pool,
  `pools.<pool>.<setting>`), never a value. A `tenant.create` row of the file
  also has `source: "tenants_file"`.
- **`tenant.undeclare`** (`ok`): the tenants file no longer lists the tenant
  (`detail.pool` is `null`) or its pool `detail.pool`. The server removes
  nothing.

### Denied requests

When the authorization refuses a request on a route above, the server writes a row with the same `action`, `denied` and no `target`. `detail` has the `reason` (`tenant_access_denied`, `insufficient_role`, `platform_admin_required`) and the `path`. `tenant_id` is the tenant in the path, so a tenant admin sees the attempts on its tenant. It is `null` when the tenant does not exist.

`path` is the template of the route, for example `/v1/tenants/acme/secrets/{name}`. The server fills in only a tenant that exists and an ID that is a UUID. A different value in the path can be a key or a password that the caller put in the wrong place. The record does not hold it, and it does not hold the query string.

The server does not record a denied read or a request with no valid key (`401`). It does not record a request that failed after the authorization (`404`, `409`, `500`), except as below.

The server also writes a `denied` row when it refuses a permitted request (status `4xx`) for one of these actions:

- `key.create`, `key.revoke`, `key.update`
- `trusted_key.add`, `trusted_key.revoke`
- `account.create`, `account.disable`, `account.password_reset`
- `secret.create`, `secret.rotate`, `secret.delete`
- `limit.set`, `limit.clear`, `pool.set`, `pool.delete`
- `package_source.set`, `package_source.delete`
- `tenant.create`, `tenant.delete`, `settings.set`

`detail.reason` is the error code of the response, for example `trusted_key_exists`. The row has a `target` only when the path has a known one:

- a tenant that exists
- an ID that is a UUID
- a pool that the server does not remove because it has agents (`pool_has_agents`)

A row with the reason `secret_not_found` thus does not give the name. The row holds nothing of the request body.

## Who uploaded a package

`GET /v1/tenants/{t}/workflows` and `GET /v1/tenants/{t}/workflows/{name}` return `uploaded_by`: the `actor_identity` of the first `package.upload` row of that package, or the key name. It is `null` for a package that a client uploaded before the audit record existed.

## Where the rows are

`audit_events` is in the global schema `cloacina_global`, with a tenant column. A tenant delete drops the schema of the tenant, but the audit rows stay. The platform admin reads the rows of a deleted tenant with `GET /v1/audit?tenant=<name>`.

A new tenant with the name of a removed tenant does not see the old rows. The delete writes one `tenant.removed` row (actor `tenant-removal`) in the transaction that drops the schema. The tenant routes read only the rows after the newest `tenant.removed` row. The `tenant.delete` row has no tenant, so only `GET /v1/audit` shows it.

## Failed writes

If the audit write fails, the request continues to succeed. The server logs a warning, and counts the failure in `cloacina_audit_write_errors_total`. Set an alert on each increase of that counter: each increase is an action with no audit row.

## Retention

The server does not delete audit rows. `--run-history-retention-days` has no effect on `audit_events`. Plan the disk space: one row of a few hundred bytes for each action.
