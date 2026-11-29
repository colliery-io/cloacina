---
title: "Configure Local Accounts"
description: "Set up username and password sign-in with no identity provider: provision accounts, sign in to get an API key, and refresh or end the session."
sidebar:
  order: 26
---

Local accounts give API keys to people without an identity provider (IdP). A
tenant admin provisions accounts with a username and a password. A user signs
in and gets a short-lived API key for that tenant. Use local accounts when you
want sign-in for the UI and the API, but you do not operate an OpenID Connect
(OIDC) provider. For the trust model of keys and authorization, see
[Security Model](../../../explanation/service/security-model/). For OIDC, see
[Configure OIDC Single Sign-On](../configure-oidc-sso/).

Local accounts are a feature of `cloacina-server` only, with PostgreSQL. They
have no meaning in embedded mode or daemon mode.

## Prerequisites

- A running `cloacina-server`. See [Deploying the API Server](../deploying-the-api-server/).
- A tenant admin key for the tenant: a platform admin key (`is_admin`), or a
  key with `role=admin` for that tenant. See [Manage API Keys](../manage-api-keys/).
- The tenant exists.

The examples use the tenant `acme` and the tenant admin key `$ADMIN`. The
server is at `http://localhost:8080`.

## 1. Provision an account

A tenant admin creates accounts in the tenant. `role` is the tenant role of
the account: `read`, `write` or `admin`. Each key that the account gets has
this role. The server rejects all other roles with `400`.

```bash
curl -X POST http://localhost:8080/v1/tenants/acme/accounts \
  -H "Authorization: Bearer $ADMIN" \
  -H "Content-Type: application/json" \
  -d '{"username": "alice", "password": "<initial-password>", "role": "write"}'
```

A username is unique in a tenant. Different tenants can have the same
username. Thus one person can have accounts in many tenants. See
[People in many tenants](#people-in-many-tenants). The server keeps an
argon2id hash of the password. It never stores or logs the password text.

## 2. Sign in to get an API key

The sign-in route is public, because the caller has no key yet. The server
checks the credentials and returns a new API key for the tenant. The key
expires after 15 minutes.

```bash
curl -X POST http://localhost:8080/v1/auth/local/login \
  -H "Content-Type: application/json" \
  -d '{"username": "alice", "password": "<password>", "tenant": "acme"}'
# => { "key": "clk_…", "tenant_id": "acme", "role": "write", "expires_at": "…" }
```

Use the `key` as the `Authorization: Bearer` value in the subsequent calls. A
wrong username, a wrong password and a disabled account all get the same `401`
error. Thus a caller cannot find which accounts exist.

In the web UI, the *Username & password* tab of the connect screen does the
same sign-in. The UI keeps the key and opens the signed-in session.

### Failed sign-in attempts

The server counts failed sign-in attempts for each username and for each
source address. When a count gets to its limit, the server locks that username
or address. A locked sign-in gets `429` with a `Retry-After` header. For a
username, each subsequent failure doubles the lock time, up to the maximum.
For an address, the lock time is the maximum at once. The server keeps the
counts in the database, so a lock applies on all replicas.

| Env var | Default | Purpose |
|---------|---------|---------|
| `CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD` | `5` | Failures for one username before the lock. |
| `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD` | `50` | Failures from one source address before the lock. `0` turns off the address count. |
| `CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S` | `30` | The first lock time, in seconds. |
| `CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S` | `900` | The maximum lock time, in seconds. After this time with no failure, the server forgets a count. |
| `CLOACINA_TRUST_PROXY_HEADERS` | off | Set to `1` to read the source address from `X-Forwarded-For`. |

If the server is behind a reverse proxy, all users have the address of the
proxy. In this case, do one of these steps:

- Set `CLOACINA_TRUST_PROXY_HEADERS=1`. Do this only if the proxy replaces
  `X-Forwarded-For`.
- Set `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD=0`. Then only the username count
  applies.

## 3. Manage accounts

All the account routes are in the tenant path. They need a tenant admin key.

```bash
# List the accounts of the tenant
curl -H "Authorization: Bearer $ADMIN" \
  http://localhost:8080/v1/tenants/acme/accounts

# Disable an account (its current keys work until they expire or are revoked)
curl -X DELETE -H "Authorization: Bearer $ADMIN" \
  http://localhost:8080/v1/tenants/acme/accounts/<account_id>

# Reset the password of an account
curl -X POST http://localhost:8080/v1/tenants/acme/accounts/<account_id>/password \
  -H "Authorization: Bearer $ADMIN" -H "Content-Type: application/json" \
  -d '{"password": "<new-password>"}'
```

The server disables an account. It does not delete it. A disabled account
cannot sign in. A refresh (see below) also fails for it, and the server
revokes the key of that refresh. Thus its sessions end at the next refresh.

A password reset does not revoke the current keys of the account. The UI
gives the same operations on the **Accounts** page.

## 4. Refresh a session and end it

The keys of a sign-in expire after 15 minutes. Get a new key before the key
expires. Do not keep a long-lived credential.

```bash
# Check that the account is active, get a new key, revoke the old key
curl -X POST -H "Authorization: Bearer $KEY" http://localhost:8080/v1/auth/refresh

# Revoke the current key and clear the session
curl -X POST -H "Authorization: Bearer $KEY" http://localhost:8080/v1/auth/logout
```

The web UI refreshes the key of the active connection every 10 minutes. Thus
the session of a signed-in user continues. The UI does not refresh a
long-lived API key that a user pastes.

## People in many tenants

The tenant is the isolation boundary. A key always has one tenant. A person
who works in many tenants has one account in each tenant, and one key for each
tenant. The tenant switcher of the UI changes between them.

For example, `alice` can have two separate accounts: `admin` in `acme`, and
`read` in `public`. Each key can get to its own tenant only. A call to the other tenant
gets `403`. For the reason that the subject has one tenant, see the
[Security Model](../../../explanation/service/security-model/#multi-tenant-individuals).

## See also

- [Configure OIDC Single Sign-On](../configure-oidc-sso/): sign-in through an IdP.
- [Manage API Keys](../manage-api-keys/): long-lived keys that you create directly.
- [Security Model](../../../explanation/service/security-model/): the attribute-based access control (ABAC) layer and the session lifecycle.
