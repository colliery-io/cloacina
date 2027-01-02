---
title: "Tenants File"
description: "The format of the tenants file: each field of the file, of a tenant, of a pool, of a workflow secret and of a member, with its type, its default and its rules."
sidebar:
  order: 7
---

The tenants file declares tenants, their agent pools, the Secrets of the
pools, the workflow secrets and the members of each tenant.
`cloacina-server` reads it with `--tenants-file`, and makes the database
match it. For the steps, see
[Declare Tenants in Git](../../how-to/service/declare-tenants-in-git/). For
what the server does with the file, see
[The tenants file](../http-api/#the-tenants-file) in the HTTP API reference.

## The file

The file is YAML. The server reads `apiVersion: cloacina.io/v1` and
`kind: Tenants`.

| Field | Type | Default | Rules |
|---|---|---|---|
| `apiVersion` | string | — | Required. Always `cloacina.io/v1`. The server names the version that it reads when the value is different. |
| `kind` | string | — | Required. Always `Tenants`. |
| `allow_empty` | boolean | `false` | A file with no tenant is valid only with `allow_empty: true`. |
| `tenants` | list of [tenants](#tenant) | `[]` | A name occurs one time. |

- Each level refuses an unknown field, so a field with a typing error does
  not go away with no error.
- An empty `tenants` list marks each declared tenant as undeclared. Thus a
  file with no tenant needs `allow_empty: true`.

## Tenant

| Field | Type | Default | Rules |
|---|---|---|---|
| `name` | string | — | Required. The rules of `POST /v1/tenants`: see [Tenant names](#tenant-names). |
| `max_agents` | integer, 0 or more | the server-wide limit | The agent limit of the tenant: the most agents of the pool `default`. It is the limit of `POST /v1/tenants/{tenant_id}/limits`. Absent: the server clears the limit of the tenant. |
| `refuse_dirty_packages` | boolean | `false` | The setting of `PATCH /v1/tenants/{tenant_id}/settings`. The upload refuses a package whose source is dirty. |
| `max_priority` | integer, 0 to 10 | `0` | The best [priority](../../explanation/priority/) that the work of the tenant can have. It is the limit of `PUT /v1/tenants/{tenant_id}/limits/priority`. 0, or absent: no limit. |
| `pools` | map of pool name to [pool settings](#pool-settings) | `{}` | The pools of the tenant. |
| `workflow_secrets` | list of [workflow secrets](#workflow-secret) | `[]` | The Kubernetes Secrets that named packages of the tenant get. |
| `members` | list of [members](#member) | `[]` | The people of the tenant, by email. |

The file has no description and no password of a tenant. The server makes
the password of the database user, as `POST /v1/tenants` does.

### Tenant names

- 1 to 63 characters: letters, digits and `_`. The first character is a
  letter or `_`.
- The server refuses the names of PostgreSQL (`public`, `pg_catalog`,
  `information_schema`, `pg_temp`, `postgres` and the `pg_` roles), and
  `cloacina_global`.
- Two tenants cannot share a Kubernetes namespace (`cloacina-tenant-<name>`).
  Names that differ only in case or in `_` share one namespace. The check
  covers the other tenants of the file. At apply, it also covers the tenants
  of the database that the file does not list.

## Pool settings

A pool name is a key of `pools`. It has lowercase letters, digits and `-`,
with a letter or a digit at each end, and 40 characters at most. The map
cannot hold a name two times.

The settings of a pool are the body of
`PUT /v1/tenants/{tenant_id}/pools/{pool}` and the JSON of
`cloacinactl tenant pool set --file`. One body works in the three places, and
the checks are the same.

| Field | Type | Default | Rules |
|---|---|---|---|
| `cpu_request` | quantity | `CLOACINA_AGENT_CPU_REQUEST` | A Kubernetes quantity (`500m`, `2`). |
| `memory_request` | quantity | `CLOACINA_AGENT_MEMORY_REQUEST` | A Kubernetes quantity (`8Gi`). |
| `cpu_limit` | quantity | `CLOACINA_AGENT_CPU_LIMIT` | More than zero. A request above its limit is refused. The check compares with the server-wide value of the one that the pool does not set. |
| `memory_limit` | quantity | `CLOACINA_AGENT_MEMORY_LIMIT` | As `cpu_limit`. |
| `max_concurrency` | integer | the default of the agent | 1 to 1024. The tasks that one agent runs at the same time. |
| `warm_worker_idle_seconds` | integer | `60` | 1 to 86400. |
| `image` | string | `CLOACINA_AGENT_IMAGE` | 1 to 512 characters, with no space and no control character. |
| `service_account_name` | string | the `default` ServiceAccount of the namespace | A Kubernetes name: lowercase letters, digits, `-` and `.`, 253 characters at most. Two pools of a tenant with one ServiceAccount must have the same annotations. |
| `service_account_annotations` | map of string to string | `{}` | Needs `service_account_name`. 32 entries at most. A value has 4096 bytes at most. |
| `pod_labels` | map of string to string | `{}` | 32 entries at most. A Kubernetes label key and value. The server refuses the labels that the actuator sets. |
| `pod_annotations` | map of string to string | `{}` | 32 entries at most. A value has 4096 bytes at most. |
| `automount_service_account_token` | boolean | `false` | The `automountServiceAccountToken` of the pods. |
| `extra_egress` | list of `{cidr, ports}` | `[]` | 64 rules at most. `cidr` is an IPv4 or IPv6 block with no host bits. `ports` is a list of `{port, protocol}`, 32 at most: `port` 1 to 65535, `protocol` `TCP` (default), `UDP` or `SCTP`. No ports: each port. |
| `min_agents` | integer | `max_agents` | Not for `default`. At most `max_agents`. `0` lets the pool scale to zero. |
| `max_agents` | integer | — | Required for each pool other than `default`, and not for `default`. 1000 at most. The agent limit of the tenant (`max_agents` of the tenant) is the max of `default`. |
| `tenant_env` | boolean | `true` | `false` leaves the Secret `cloacina-tenant-env` out of the pods of the pool. |
| `secret_env` | list of Secret names | `[]` | The pods get each key of each Secret as an environment variable, in this order, after `cloacina-tenant-env`. |
| `secret_files` | list of `{secret, mount_path}` | `[]` | The pods mount each Secret as files, read-only, mode 0440. `mount_path` is optional. Its default is `/var/run/cloacina/secrets/<secret>`. |

- A quantity is a string or a YAML number. YAML reads `cpu_limit: 2` as a
  number. The server reads the number as the string `"2"`, the type of the
  API, and then checks it.
- A Secret name of `secret_env` and `secret_files` is a Kubernetes name of
  253 characters at most. A pool names one Secret one time in each list, and
  16 Secrets at most in the two lists.
- The server refuses the Secrets that hold its own credentials:
  `cloacina-agent-key`, `cloacina-extra-ca-bundle`, `cloacina-compiler-db`,
  `cloacina-package-sources` and `cloacina-package-sources-operator`. For
  `cloacina-tenant-env`, use `tenant_env`.
- A `mount_path` is below `/var/run/cloacina/secrets/`. Each part has only
  letters, digits, `-`, `_` and `.`, and is not `.` or `..`. The path has 1024
  bytes at most. Two Secrets of a pool cannot share a folder, and a folder
  cannot be inside another.
- `default: {}` (or `default:` with no value) declares the pool `default`
  with no settings of its own. If the file does not list `default`, the pool
  runs on the server-wide values, and the API can still change it.

For what the pods get, see
[Give a pool its own Secrets](../../how-to/service/deploy-an-execution-agent-fleet/#give-a-pool-its-own-secrets).

## Workflow secret

| Field | Type | Default | Rules |
|---|---|---|---|
| `name` | string | — | Required. The name that a task reads with `ctx.secret(name)`. A DNS-1123 label: lowercase letters, digits and `-`, with a letter or a digit at each end, 63 characters at most. One time in a tenant. |
| `secret` | string | — | Required. The Kubernetes Secret in the namespace of the tenant. The rules of a pool Secret name apply, and the reserved names too. |
| `packages` | list of strings | — | Required. The packages whose tasks get the secret. At least one name. A name is not empty. |

A workflow secret holds no value. A name is a workflow secret or a stored
secret of the tenant, not both. The server skips an entry with the name of a
stored secret. For the delivery and its limits, see
[Workflow secrets of the tenants file](../../how-to/workflows/use-secrets/#workflow-secrets-of-the-tenants-file).

## Member

| Field | Type | Default | Rules |
|---|---|---|---|
| `email` | string | — | Required. One `@`. Before it: 1 to 64 characters, with no space, no control character and none of `@ < > , ; "`. After it: DNS labels with at least one `.`. 254 characters at most. One time in a tenant, with no regard to case. |
| `role` | string | — | Required. `read`, `write` or `admin`. |
| `max_priority` | integer | no limit | 0 to 10. The highest priority that the person can set, as the third field of a rule of `CLOACINA_OIDC_MAP`. |

The server makes an `email:` rule of the OIDC allowlist from each member.
For the rules and their order, see
[Members from the tenants file](../../how-to/service/configure-oidc-sso/#members-from-the-tenants-file).

## Validation

- One error refuses the whole file. The server applies nothing, and the last
  applied file stays in force.
- The check does not stop at the first error. It gives each error with its
  place, for example `tenants[1].pools.etl (tenant 'payments'): max_agents:
  ...`. In one pool, it gives the first error only, as the pool route does.
- `cloacina-server check-tenants-file PATH` runs the same check with no
  database and no cluster. It prints `PATH: valid: N tenants, N pools, N
  workflow secrets` and exits 0, or prints each error and exits 1. It reads
  the server-wide agent resources from the same `CLOACINA_AGENT_*` variables
  as the server.
- Two checks need the database, so only the server does them. The first
  check finds a namespace that a tenant of the database holds. The second
  check finds a workflow secret with the name of a stored secret.

## The Helm chart values

The `cloacina-server` chart renders the file from its values. The schema of
the chart (`values.schema.json`) has the same fields and the same types as
this page. Helm checks the values at `helm template`, `helm install` and
`helm upgrade`. The schema refuses an unknown field in `tenants`, and leaves
the other values open.

| Value | Default | Effect |
|---|---|---|
| `tenants.items` | `[]` | The tenants of the file. Each item is a [tenant](#tenant). The chart writes them into the ConfigMap `<release>-tenants`, with `apiVersion` and `kind`. |
| `tenants.allowEmpty` | `false` | Writes `allow_empty: true` into the file. With no items, it turns on a file with no tenant. |
| `tenants.existingConfigMap` | `""` | A ConfigMap that holds the whole file. The chart mounts it in place of its own ConfigMap, and does not use `items` and `allowEmpty`. |
| `tenants.existingConfigMapKey` | `tenants.yaml` | The key of the file in `existingConfigMap`. |
| `tenants.pollSeconds` | `30` | `--tenants-file-poll-s`. |

The chart turns the file on when `items` is not empty, when `allowEmpty` is
`true`, or when `existingConfigMap` has a value. It mounts the ConfigMap at
`/etc/cloacina/tenants` as a folder and gives `--tenants-file`. With no
`tenants` values, the chart renders the same objects as before.

## Full example

```yaml
apiVersion: cloacina.io/v1
kind: Tenants
tenants:
  - name: payments
    max_agents: 6
    refuse_dirty_packages: true
    max_priority: 2
    pools:
      default:
        cpu_request: 500m
        memory_limit: 4Gi
        max_concurrency: 4
        secret_env: [payments-shared]
      etl:
        min_agents: 0
        max_agents: 4
        cpu_limit: 2
        memory_limit: 8Gi
        image: ghcr.io/colliery-io/cloacina-agent:0.15.0
        service_account_name: payments-etl
        service_account_annotations:
          eks.amazonaws.com/role-arn: arn:aws:iam::111122223333:role/payments-etl
        pod_labels:
          team: payments
        automount_service_account_token: true
        extra_egress:
          - cidr: 198.51.100.0/24
            ports:
              - port: 5432
        tenant_env: false
        secret_env: [etl-warehouse]
        secret_files:
          - secret: etl-tls
          - secret: etl-ssh
            mount_path: /var/run/cloacina/secrets/ssh
    workflow_secrets:
      - name: orders-db
        secret: orders-db-credentials
        packages: [orders-etl]
    members:
      - email: robin@example.org
        role: admin
      - email: sam@example.org
        role: write
        max_priority: 3
  - name: analytics
    pools:
      default: {}
```

In the Helm chart, the items of `tenants` are the same:

```yaml
tenants:
  items:
    - name: payments
      max_agents: 6
      pools:
        default:
          memory_limit: 4Gi
    - name: analytics
```

## See also

- [Declare Tenants in Git](../../how-to/service/declare-tenants-in-git/)
- [The tenants file](../http-api/#the-tenants-file): the apply, the write
  guards and `GET /v1/tenants-file`.
- [Server flags](../server-flags/#cloacina-server--tenants-file):
  `--tenants-file`, `--tenants-file-poll-s` and `check-tenants-file`.
- [Metrics catalog](../metrics-catalog/): the `cloacina_tenants_file_*`
  metrics.
