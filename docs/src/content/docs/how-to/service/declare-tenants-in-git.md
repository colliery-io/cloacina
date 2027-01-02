---
title: "Declare Tenants in Git"
description: "Keep the tenants, their agent pools, pool Secrets, workflow secrets and members in a tenants file in git: from the server chart values, from a ConfigMap of your own, or with a server that you run by hand."
sidebar:
  order: 26
---

`cloacina-server` can read a **tenants file**. The file declares the tenants
with their agent limit, their priority limit and their `refuse_dirty_packages`
setting. It also declares their agent pools with the pool Secrets, their
workflow secrets and their members. The server makes the database match the
file. You keep the file in git, and a change of the file is a commit. For each
field, see the
[Tenants File reference](../../../reference/tenants-file/).

## Prerequisites

- A `cloacina-server` with the flag `--tenants-file`, on PostgreSQL.
- A platform admin key, for `cloacinactl tenants-file status`.
- The Kubernetes actuator, for pool Secrets and workflow secrets. The Docker
  actuator ignores them and logs a warning.

## 1. Declare the tenants in the chart values

The `cloacina-server` chart renders the file from the value `tenants.items`.
Thus a new tenant is a change of the values of the server release. ArgoCD, or
`helm upgrade`, syncs it.

```yaml
# values.yaml of the cloacina-server release
tenants:
  items:
    - name: payments
      max_agents: 6
      pools:
        default:
          cpu_request: 500m
          memory_limit: 4Gi
          max_concurrency: 4
        etl:
          min_agents: 0
          max_agents: 4
          cpu_limit: 2
          memory_limit: 8Gi
          secret_env: [etl-warehouse]
      workflow_secrets:
        - name: orders-db
          secret: orders-db-credentials
          packages: [orders-etl]
      members:
        - email: robin@example.org
          role: admin
    - name: analytics
      pools:
        default: {}
```

The chart does these steps:

- It writes the ConfigMap `<release>-tenants`. The key `tenants.yaml` holds
  `apiVersion: cloacina.io/v1`, `kind: Tenants` and the items.
- It mounts the ConfigMap read-only at `/etc/cloacina/tenants`, as a folder.
  It gives the server `--tenants-file /etc/cloacina/tenants/tenants.yaml` and
  `--tenants-file-poll-s` (`tenants.pollSeconds`, default `30`).
- The pod template has no checksum of the ConfigMap. Thus a change of the
  tenants does not restart the server. The server reads the new file at its
  next poll.
- Helm checks `tenants` against the schema of the chart
  (`values.schema.json`) at `helm template`, `helm install` and
  `helm upgrade`. A field with a typing error stops the sync, before the
  server sees the file.

To declare no tenant, set `tenants.allowEmpty: true`. A file with no tenant is
valid only with it.

## 2. Or mount a ConfigMap of your own

If another tool owns the file, put the whole file into a ConfigMap, and give
its name to the chart:

```yaml
tenants:
  existingConfigMap: cloacina-tenants
  existingConfigMapKey: tenants.yaml   # the default
```

The ConfigMap holds the whole file, with `apiVersion` and `kind`. The chart
mounts it in place of its own ConfigMap. It does not use `tenants.items` and
`tenants.allowEmpty`.

## 3. Or give the file to a server that you run by hand

```bash
cloacina-server --tenants-file /etc/cloacina/tenants.yaml --tenants-file-poll-s 30
```

The variables are `CLOACINA_TENANTS_FILE` and `CLOACINA_TENANTS_FILE_POLL_S`.
`cloacinactl server start` takes the same flags, or the keys
`[server].tenants_file` and `[server].tenants_file_poll_s`.

If you mount a ConfigMap yourself, mount it as a folder. Do not use `subPath`:
the kubelet does not update a file of a `subPath` mount.

## When a change applies

- Each replica of the server reads the file at start and then each
  `--tenants-file-poll-s` seconds. It computes the SHA-256 digest of the
  content. A new digest starts a check and an apply. The same digest does
  nothing.
- The read follows the symlinks of the path. Thus the server sees the update
  of a ConfigMap volume.
- One replica applies the file, under a PostgreSQL advisory lock. The other
  replicas skip the apply.
- A change of the file never restarts the server.
- On Kubernetes, the kubelet copies a ConfigMap change into the pod after a
  delay of its own. Then the server sees it at its next poll. Plan for
  minutes, not seconds.
- The fleet applies a pool change as for an API write. A changed pod setting
  replaces the agents of the pool one by one.

## Check the file in CI

`cloacina-server check-tenants-file` checks a file with no database and no
cluster. It is the check of the server.

```bash
cloacina-server check-tenants-file tenants.yaml
# tenants.yaml: valid: 2 tenants, 3 pools, 1 workflow secrets
```

A file that is not valid gives each error with its place, and exit code 1:

```text
tenants.yaml: refused: 2 errors
  tenants[0].pools.etl (tenant 'payments'): max_agents: the pool 'etl' needs it; a pool other than 'default' runs exactly that many agents
  tenants[1] (tenant 'payments'): the tenant 'payments' is named twice; it is first at tenants[0]
```

- The command reads the server-wide agent resources from the
  `CLOACINA_AGENT_*` variables, as the server does. Give it the values of
  the server, so that it compares a request with the same limit.
- For chart values, render the ConfigMap and check its key `tenants.yaml`.
  Use `helm template <release> <chart> -f values.yaml --show-only
  templates/tenants-configmap.yaml`.
- The server does two more checks that need the database. A tenant of the
  file cannot share a Kubernetes namespace with a tenant of the database. A
  workflow secret cannot have the name of a stored secret of the tenant.

## When the file is not valid

- One error refuses the whole file. The server applies nothing. The last
  applied file stays in force, and so do the members of the last valid file.
- The server logs `tenants file refused; the last applied file stays in
  force` with the first error. The gauge `cloacina_tenants_file_valid` is
  `0`. `cloacinactl tenants-file status` gives each error.
- At start, a file that is not valid does not stop the server. A file that
  the server cannot read stops the start: a typing error in the path does
  not start a server with no declared tenants.
- An apply can fail for one tenant (for example, the database is not
  available). The other tenants apply. The outcome is `failed`, and the
  server tries the tenant again at each poll.

## Adopt the tenants that you have

A tenant can exist already, made with `cloacinactl tenant create` or
`POST /v1/tenants`. When the file names it, the server **adopts** it:

- The values of the file replace the stored values: the agent limit, the
  priority limit, the setting `refuse_dirty_packages`, and each pool of the
  file.
- An absent `max_agents` clears the agent limit of the tenant. An absent
  `max_priority` clears its priority limit. An absent `refuse_dirty_packages`
  is `false`.
- A pool that the tenant has and the file does not list stays, with its
  agents. The status lists it as `undeclared`, and the API can change it.
- The audit row `tenant.adopt`, of the actor `server`, names each field that
  changed. It holds no value.

Before you adopt a tenant, copy its present values into the file. Use
`cloacinactl tenant pool list <tenant>` and
`cloacinactl tenant pool get <tenant> <pool>`. Then check the file, and read
`cloacinactl tenants-file status` after the apply.

## Remove a tenant, a pool or a member

The server never deletes what the file stops to list:

- **A tenant.** The tenant becomes `undeclared`. Its schema, keys, pools,
  agents and workflow secrets stay. The API manages it again. The server
  logs a warning and writes the audit row `tenant.undeclare`. The rules of
  its members leave the OIDC allowlist: the next refresh of their sessions
  gets `401`.
- **A pool.** The pool becomes `undeclared`. Its settings and agents stay,
  and the API can change it.
- **A workflow secret.** The server deletes the reference. The tasks of the
  packages lose the secret at once. The value stays in the Kubernetes
  Secret.
- **A member.** The next refresh of the session of that person gets `401`.

To delete a declared tenant:

1. Take the tenant out of the file, and commit.
2. Wait until `cloacinactl tenants-file status` shows the tenant as
   `undeclared`.
3. Delete it: `cloacinactl tenant delete <tenant>`. See
   [Decommission a Tenant](../decommission-a-tenant/).

To delete a declared pool, take it out of the file first. Then set its
`max_agents` to 0 with `cloacinactl tenant pool set`, wait for its agents to
stop, and use `cloacinactl tenant pool delete`.

## What the API refuses

The file owns what it declares. The API refuses each write to it with
`409 declared_in_tenants_file`. The message names the tenant, the pool or
the secret, and the path of the file. A platform admin key gets this
refusal too.

| Write | Refused when |
|---|---|
| `cloacinactl tenant create`, `POST /v1/tenants` | the file declares the name |
| `cloacinactl tenant delete`, `DELETE /v1/tenants/{schema_name}` | the file declares the tenant |
| The agent limit, `POST` and `DELETE /v1/tenants/{tenant_id}/limits` | the file declares the tenant |
| `cloacinactl tenant priority-limit set` and `clear`, `PUT` and `DELETE /v1/tenants/{tenant_id}/limits/priority` | the file declares the tenant |
| The settings, `PATCH /v1/tenants/{tenant_id}/settings` | the file declares the tenant |
| `cloacinactl tenant pool set`, `PUT .../pools/{pool}` | the file declares the pool, or the file declares the tenant and the pool is new |
| `cloacinactl tenant pool delete`, `DELETE .../pools/{pool}` | the file declares the pool |
| `cloacinactl secret`, the writes of `.../secrets` | the file declares the name as a workflow secret of the tenant |

- `cloacinactl tenant list` and `tenant pool list|get` show `MANAGED_BY`:
  `file` or `api`. The API answers have `managed_by`. A tenant that the file
  no longer lists also has `undeclared_at`.
- The guard reads what the server applied, not the file on disk.
  `POST /v1/tenants` can make a tenant that a new file names before its
  apply. The next apply then adopts it.
- Keys, accounts, trusted keys, package sources, other secrets,
  `fleet/provision`, workflows and executions stay writable.

For the full rules, see
[The tenants file](../../../reference/http-api/#the-tenants-file) in the HTTP
API reference.

## Watch the file

`cloacinactl tenants-file status` prints the state of the file. It needs a
platform admin key:

```text
file:            /etc/cloacina/tenants/tenants.yaml
poll:            30s
outcome:         applied
last read:       9f2c…
applied digest:  9f2c…
applied at:      2026-12-12T10:00:00+00:00

TENANT     POOL     STATUS      DIGEST
analytics           declared    9f2c41d0a7b3
analytics  default  declared    9f2c41d0a7b3
payments            declared    9f2c41d0a7b3
payments   default  declared    9f2c41d0a7b3
payments   etl      declared    9f2c41d0a7b3
payments   gpu      undeclared
```

- `GET /v1/tenants-file` gives the same state as JSON. `last read` is the
  digest at the last read of the replica that answers.
- `outcome` is `applied`, `refused`, `failed` or `none`. For `refused` and
  `failed`, the status lists the errors.
- The table lists each declared and undeclared tenant and pool. A pool of a
  declared tenant that the file does not list is `undeclared`.

The metrics are in the
[Metrics catalog](../../../reference/metrics-catalog/):

| Metric | Use it to |
|---|---|
| `cloacina_tenants_file_valid` | Alert when a replica refused the file (`0`). |
| `cloacina_tenants_file_applies_total{outcome}` | Count the applies, refusals and failures. |
| `cloacina_tenants_file_last_applied_timestamp_seconds` | See when the replica that applied last did it. |
| `cloacina_tenants_file_undeclared{kind}` | Count the undeclared tenants and pools. |
| `cloacina_pool_secret_missing{tenant,pool}` | Find a pool whose pods wait for a Secret. |

## Pool Secrets, workflow secrets and members

- [Give a pool its own Secrets](../deploy-an-execution-agent-fleet/#give-a-pool-its-own-secrets):
  `tenant_env`, `secret_env`, `secret_files`, and a Secret that is not there.
- [Workflow secrets of the tenants file](../../workflows/use-secrets/#workflow-secrets-of-the-tenants-file):
  which tasks get the value, and the limits of the boundary.
- [Members from the tenants file](../configure-oidc-sso/#members-from-the-tenants-file):
  `email:` rules of the OIDC allowlist.

## Before you use the new pool fields

An older `cloacinactl` does not know the pool fields `tenant_env`,
`secret_env` and `secret_files`. When it writes a pool, it removes them.
Update `cloacinactl` on each machine first. A write to a declared pool gets
`409` from any `cloacinactl`.

## See also

- [Tenants File reference](../../../reference/tenants-file/)
- [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/)
- [Multi-Tenancy](../../../explanation/service/multi-tenancy/)
