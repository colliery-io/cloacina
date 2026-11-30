---
title: "Manage API Keys"
description: "Create, list, and revoke API keys for the Cloacina server with cloacinactl or the REST API."
sidebar:
  order: 25
---

Each call to the HTTP API of `cloacina-server` needs an API key. This guide
shows how to create, list and revoke keys with `cloacinactl`, and with the
equivalent REST endpoints. For the trust model of keys, roles and the bootstrap
key, see [Security Model](../../../explanation/service/security-model/).

## Prerequisites

- `cloacinactl`, and a server that you can connect to.
- An **admin** key. At the first start, the server writes a bootstrap admin
  key to `~/.cloacina/bootstrap-key`. See
  [Deploy a Server](../../../tutorials/service/01-deploy-a-server/).

Give `--server` and `--api-key` to each command, or save a profile. See
[Use CLI Profiles](../use-cli-profiles/).

## Create a key

```bash
cloacinactl key create ci-bot --role write \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
```

`--role` is `read`, `write`, `admin` or `agent`. The default of the CLI is
`read`. The response shows the secret **one time** only. Keep it immediately,
because you cannot get it again.

| Role | What the key can do |
|------|---------------------|
| `read` | List and inspect its tenant. |
| `write` | All of `read`, and upload packages, run workflows, operate triggers, fire and pause reactors, and inject events into accumulators. |
| `admin` | All of `write`, and manage the keys, local accounts, secrets, trusted keys, audit record and fleet size of its tenant. |
| `agent` | Act as an agent, and nothing else. Give this role to the key of an agent that you start yourself. |

The API needs the role in the request. `POST /v1/auth/keys` and
`POST /v1/tenants/{tenant_id}/keys` answer `400` when the body has no `role`.
For the full list of permissions of each role, see the
[Security Model](../../../explanation/service/security-model/#authorization-permissions-roles-and-the-route-table).

The tenant of a command is `--tenant`, or else the tenant of the profile.

**Tenant of the key:** without a tenant, `key create` calls
`POST /v1/auth/keys`. Only a platform admin key can call this endpoint. The
new key belongs to the built-in **`public`** tenant. With `--tenant acme`,
`key create` calls `POST /v1/tenants/acme/keys`. A platform admin key or an
`admin` key of that tenant can call this endpoint. The new key belongs to
`acme`:

```bash
cloacinactl key create acme-bot --role write --tenant acme \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
```

The same call over HTTP. The `key` field of the response contains the secret:

```bash
curl -s -X POST http://127.0.0.1:8080/v1/tenants/acme/keys \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{"name": "acme-bot", "role": "write"}' | jq -r '.key'
```

## Rotate a platform admin key

A platform admin key (`is_admin = true`, no tenant) can use all routes. The
bootstrap key is a platform admin key. To rotate it, do these steps:

1. Make a new platform admin key.
2. Keep the new key in a safe location.
3. Revoke the old key with the new key.

```bash
cloacinactl key create ops-admin --platform-admin \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
cloacinactl key revoke <old-key-id> --force \
  --server http://127.0.0.1:8080 --api-key "$NEW_ADMIN_KEY"
```

You cannot use `--platform-admin` with `--role` or with `--tenant`. The key
gets the role `admin` and no tenant. It has no expiry, unless you give
`--expires-at`. Only a platform admin key can make one. The server does not
revoke the last live platform admin key (`409`).

## Keys that expire

A key can have an expiry. Give `--expires-at` (or `"expires_at"` in the body)
an RFC 3339 time in the future:

```bash
cloacinactl key create ci-bot --role write --expires-at 2027-01-31T00:00:00Z \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"

curl -s -X POST http://127.0.0.1:8080/v1/tenants/acme/keys \
  -H "Authorization: Bearer $ADMIN_KEY" \
  -H "Content-Type: application/json" \
  -d '{"name": "acme-bot", "role": "write", "expires_at": "2027-01-31T00:00:00Z"}'
```

The response and the key list show `expires_at`. A key with no `expires_at`
does not expire. The server rejects a time in the past, or a value that is not
an RFC 3339 time, with `400` `invalid_expires_at`. After the expiry, all
routes answer `401` with the code `key_expired`.

**Agents.** The Kubernetes actuator gives its agents keys that expire after
30 days. It replaces a key 10 days before the expiry. You do not have to do
anything. The server flags `--agent-key-lifetime-days`
(`CLOACINA_AGENT_KEY_LIFETIME_DAYS`, default 30) and `--agent-key-rotate-days`
(`CLOACINA_AGENT_KEY_ROTATE_DAYS`, default 10) change these values. The keys
of the Docker actuator do not expire.

An agent that you start yourself logs the expiry of its key when it
registers. It logs a warning in the last 10 days before the expiry. Before the
expiry, do these steps:

1. Create a new key with the role `agent`.
2. Restart the agent with the new key.
3. Revoke the old key.

## List keys

```bash
cloacinactl key list --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
```

`key list` calls `GET /v1/auth/keys`, so it needs a platform admin key. Add
`--output json` for scripts. The server never returns the secrets. It returns
only the key IDs, the names, the roles and the metadata.

## Revoke a key

```bash
cloacinactl key revoke <key-id> --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
```

`key revoke` calls `DELETE /v1/auth/keys/{key_id}`, so it needs a platform
admin key. The revocation is immediate. The CLI asks for a confirmation. To
skip it in automation, add `--force`.

A tenant admin lists and revokes the keys of the tenant with `--tenant`.
The commands then call the tenant routes in the next table:

```bash
cloacinactl key list --tenant acme --server http://127.0.0.1:8080 --api-key "$ACME_ADMIN_KEY"
cloacinactl key revoke <key-id> --tenant acme --server http://127.0.0.1:8080 --api-key "$ACME_ADMIN_KEY"
```

## REST equivalents

The CLI calls these endpoints. For the full details, see the
[HTTP API Reference](../../../reference/http-api/).

| Action | Method + path |
|--------|---------------|
| Create (public tenant) | `POST /v1/auth/keys` (body: `{ "name": ..., "role": ..., "expires_at": ... }`, `expires_at` optional; platform admin only, tenant `public`) |
| Create (platform admin) | `POST /v1/auth/keys` (body: `{ "name": ..., "role": "admin", "platform_admin": true }`; platform admin only) |
| Create (named tenant) | `POST /v1/tenants/{tenant_id}/keys` (same body; tenant admin or platform admin) |
| List | `GET /v1/auth/keys` (platform admin) or `GET /v1/tenants/{tenant_id}/keys` (tenant admin) |
| Revoke | `DELETE /v1/auth/keys/{key_id}` (platform admin) or `DELETE /v1/tenants/{tenant_id}/keys/{key_id}` (tenant admin) |
| Set the priority limit | `PATCH /v1/tenants/{tenant_id}/keys/{key_id}` (body: `{ "max_priority": 0..10 }` or `{ "max_priority": null }`; tenant admin or platform admin) |

## Give a key its own priority limit

A key can have its own highest
[priority](../../../explanation/priority/#a-limit-on-a-key). This limit
replaces the default of its role (`write` 5, `admin` 0):

```bash
cloacinactl --tenant acme key create ops-bot --role write --max-priority 2
cloacinactl --tenant acme key set-priority <key-id> --max-priority 0
cloacinactl --tenant acme key set-priority <key-id> --clear
```

The limit is from 0 to 10. It cannot be better than your own limit. A `read`
or `agent` key has no limit.

A key can publish packages and create schedules. At each execution of these,
the server applies the current limit of the key. Thus a change applies to the
next execution. You do not need to publish again.

## See also

- [Security Model](../../../explanation/service/security-model/): roles, `is_admin` and the rules of the bootstrap key.
- [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/): tenant keys and credentials.
