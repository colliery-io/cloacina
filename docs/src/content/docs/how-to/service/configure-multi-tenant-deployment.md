---
title: "How to Configure a Multi-Tenant Deployment"
description: "Set up cloacina-server with a schema for each tenant, tenant API keys, and the operational caveats that you must know."
sidebar:
  order: 26
  label: "Configure a Multi-Tenant Deployment"
---

This guide shows how to create tenants and their API keys on a
`cloacina-server`, check the isolation, and rotate the bootstrap key. For the
design, see
[Multi-Tenancy Architecture](../../../explanation/service/multi-tenancy/). For
the cost of a tenant and the operational caveats, see
[HTTP API Reference](../../../reference/http-api/#operational-caveats).

Prerequisites:

- `cloacina-server` with a PostgreSQL database. SQLite has one tenant only.
  When a different Cloacina deployment uses the PostgreSQL server, the tenants
  of the two need different names: see
  [One PostgreSQL server for each deployment](../../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).
- A platform admin API key, for example the bootstrap key. See
  [The bootstrap key](../deploying-the-api-server/#the-bootstrap-key).

## 1. Create tenants

For each tenant, the server makes a PostgreSQL schema, a database user and
the grants, and runs the migrations. It also starts the runner of the tenant.

```bash
ADMIN_KEY=$(cat ~/.cloacina/bootstrap-key)
cloacinactl tenant create acme --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
cloacinactl tenant create globex --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
cloacinactl tenant list --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
```

The response does not give the database password. If you need it for direct
database tools, set it with `tenant create --password <value>`. Otherwise the
server makes a random password.

To keep the tenants in git in place of these commands, see
[Declare Tenants in Git](../declare-tenants-in-git/).

## 2. Create tenant API keys

A tenant key can get to its own tenant only. A platform admin key or an
`admin` key of the tenant can create one. For the roles, see
[Manage API Keys](../manage-api-keys/).

```bash
cloacinactl key create acme-ci --role write --tenant acme \
    --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
```

The command shows the key one time only. Store the tenant in the profile of
the key with `config profile set ... --tenant acme`; each tenant command then
uses it, and `--tenant` on a command replaces it. Keep the platform admin
profile without a tenant. See [Use CLI Profiles](../use-cli-profiles/).

## 3. Upload packages for each tenant

A package belongs to the tenant that you upload it to. Each tenant has its
own reconciler, so the package loads of one tenant have no effect on the
other tenants.

```bash
cloacinactl --profile acme-prod --tenant acme package upload acme-etl-1.2.0.cloacina
```

## 4. Check the isolation

```bash
# A tenant key cannot get to a different tenant
cloacinactl --profile acme-prod --tenant globex workflow list
# → 403 Forbidden

# A tenant key cannot create tenants
cloacinactl --profile acme-prod tenant create new-tenant
# → 403 Forbidden

# A platform admin key can do both
cloacinactl --profile admin tenant list
cloacinactl --profile admin --tenant globex workflow list
```

## 5. Rotate the bootstrap key

Rotate the bootstrap key after the first start. Make a second platform admin
key, and put it in your secret manager. Then revoke the bootstrap key. You do
not need a restart.

```bash
cloacinactl key create ops-admin --platform-admin \
    --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"

NEW_ADMIN_KEY=clk_xxx...
cloacinactl key revoke <bootstrap-key-id> --force \
    --server http://127.0.0.1:8080 --api-key "$NEW_ADMIN_KEY"
/bin/rm -f ~/.cloacina/bootstrap-key
```

The HTTP form is `POST /v1/auth/keys` with
`{"name": "ops-admin", "role": "admin", "platform_admin": true}`. The new key
has no tenant and no expiry. The server does not revoke the last live
platform admin key (`409 Conflict`), so make the new key first.

If you set the bootstrap key with `CLOACINA_BOOTSTRAP_KEY`, remove the
variable (or the Kubernetes Secret) after the first start. You cannot use a
revoked key value again.

### If you lose all platform admin keys

The recovery needs database access. On the database, run:

```sql
UPDATE cloacina_global.api_keys SET revoked_at = NOW()
WHERE is_admin = true AND revoked_at IS NULL;
```

Restart the server. No live platform admin key exists, so the bootstrap runs
again and writes a new key to `<home>/bootstrap-key`. Tenant keys continue to
work. Rotate the new key as above.

> **Do not run `DELETE FROM api_keys`.** Other rows can refer to key rows.

## Recover a tenant

At start, and then every 30 seconds, the server makes a runner for each
tenant that has none. Each runner releases the stale claims of its tenant and
runs those tasks again. There is no endpoint that restarts the runner of one
tenant. To recover a tenant that does not move its work on, restart the
server process. The schema and its data stay. To remove a tenant, see
[Decommission a Tenant](../decommission-a-tenant/).
