---
title: "Authorization: Routes and Roles"
description: "The permissions of each role and the scope, permission and audit action of each server route"
sidebar:
  order: 6
---

This page has two tables. The first table gives the permissions of each role. The second table gives the scope, the permission and the audit action of each route of the server. A test generates the tables from the authorization table in `crates/cloacina-server/src/routes/authz.rs`, and fails when this page and the code are different. For the model behind the tables, see [Authorization: permissions, roles and the route table](../../explanation/service/security-model/#authorization-permissions-roles-and-the-route-table).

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
| `limits.read` | Read the tenant's agent limit and priority limit | yes | yes | yes |  | yes |
| `pools.read` | Read the tenant's agent pools | yes | yes | yes |  | yes |
| `fleet.read` | Read the tenant's fleet view | yes | yes | yes |  | yes |
| `fleet.scale` | Provision and deprovision agents |  |  | yes |  | yes |
| `agents.read` | Read the agent roster |  |  | yes |  | yes |
| `keys.manage` | Create, list and revoke API keys |  |  | yes |  | yes |
| `accounts.manage` | Create, list and disable local accounts; reset a password |  |  | yes |  | yes |
| `secrets.manage` | Read secret metadata; create, rotate and delete secrets |  |  | yes |  | yes |
| `trusted_keys.manage` | Add, list and revoke the tenant's trusted package-signing keys |  |  | yes |  | yes |
| `settings.manage` | Read and set the tenant's settings |  |  | yes |  | yes |
| `audit.read` | Read the audit record |  |  | yes |  | yes |
| `agent.act` | Act as an agent: register, heartbeat, top up one-time keys, report a result, fetch packages; the `agent:<id>` stream |  |  |  | yes | no |
| `tenants.manage` | Create, list and delete tenants |  |  |  |  | yes |
| `compiler.read` | Read the compiler's status |  |  |  |  | yes |
| `limits.manage` | Set and clear a tenant's agent limit and priority limit |  |  |  |  | yes |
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
| GET | `/v1/auth/methods` | public | none | none (read) |
| GET | `/v1/auth/callback` | public | none | `auth.login` |
| POST | `/v1/auth/ws-ticket` | caller's key | `ws.ticket` | none: a ticket lives 60 seconds and changes nothing that lasts |
| POST | `/v1/auth/refresh` | caller's key | `session.self` | none: a refresh replaces the caller's key with one of the same scope |
| POST | `/v1/auth/memberships` | caller's key | `session.self` | `auth.login`, only for what the handler notes |
| POST | `/v1/auth/logout` | caller's key | `session.self` | `auth.logout` |
| GET | `/v1/auth/whoami` | caller's key | `session.self` | none (read) |
| POST | `/v1/tenants` | platform | `tenants.manage` | `tenant.create` |
| GET | `/v1/tenants` | platform | `tenants.manage` | none (read) |
| GET | `/v1/tenants-file` | platform | `tenants.manage` | none (read) |
| DELETE | `/v1/tenants/{schema_name}` | platform | `tenants.manage` | `tenant.delete` |
| GET | `/v1/compiler/status` | platform | `compiler.read` | none (read) |
| GET | `/v1/audit` | platform | `audit.read` | none (read) |
| GET | `/v1/packages/needs-new-build` | platform | `workflows.read` | none (read) |
| POST | `/v1/auth/keys` | platform | `keys.manage` | `key.create` |
| GET | `/v1/auth/keys` | platform | `keys.manage` | none (read) |
| DELETE | `/v1/auth/keys/{key_id}` | platform | `keys.manage` | `key.revoke` |
| POST | `/v1/tenants/{tenant_id}/limits` | platform | `limits.manage` | `limit.set` |
| DELETE | `/v1/tenants/{tenant_id}/limits` | platform | `limits.manage` | `limit.clear` |
| PUT | `/v1/tenants/{tenant_id}/limits/priority` | platform | `limits.manage` | `priority_limit.set` |
| DELETE | `/v1/tenants/{tenant_id}/limits/priority` | platform | `limits.manage` | `priority_limit.clear` |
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
| GET | `/v1/tenants/{tenant_id}/settings` | tenant in the path | `settings.manage` | none (read) |
| PATCH | `/v1/tenants/{tenant_id}/settings` | tenant in the path | `settings.manage` | `settings.set` |
| GET | `/v1/tenants/{tenant_id}/package-sources` | tenant in the path | `settings.manage` | none (read) |
| PUT | `/v1/tenants/{tenant_id}/package-sources/{name}` | tenant in the path | `settings.manage` | `package_source.set` |
| DELETE | `/v1/tenants/{tenant_id}/package-sources/{name}` | tenant in the path | `settings.manage` | `package_source.delete` |
| POST | `/v1/tenants/{tenant_id}/fleet/provision` | tenant in the path | `fleet.scale` | `fleet.provision` |
| POST | `/v1/tenants/{tenant_id}/fleet/deprovision` | tenant in the path | `fleet.scale` | `fleet.deprovision` |
| GET | `/v1/agents` | caller's key | `agents.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/limits` | tenant in the path | `limits.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/limits/priority` | tenant in the path | `limits.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/pools` | tenant in the path | `pools.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/pools/{pool}` | tenant in the path | `pools.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/fleet` | tenant in the path | `fleet.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/source` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/versions` | tenant in the path | `workflows.read` | none (read) |
| GET | `/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}` | tenant in the path | `workflows.read` | none (read) |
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
| GET | `/v1/tenants/{tenant_id}/executions/{exec_id}/context` | tenant in the path | `executions.read` | none (read) |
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
| POST | `/v1/agent/key` | caller's key | `agent.act` | `agent.key_renew` |
| POST | `/v1/agent/result` | caller's key | `agent.act` | none: one for each task; the execution history holds the outcome |
| POST | `/v1/agent/undecodable` | caller's key | `agent.act` | none: one for each refused packet; the execution history holds the outcome |
| GET | `/v1/agent/artifact/{digest}` | caller's key | `agent.act` | none (read) |
| GET | `/v1/agent/source/{digest}` | caller's key | `agent.act` | none (read) |
| GET | `/v1/agent/python-vendor/{digest}` | caller's key | `agent.act` | none (read) |
| GET | `/v1/agent/providers/{digest}` | caller's key | `agent.act` | none (read) |

<!-- authz-table:end -->
