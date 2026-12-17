---
title: "Configure Local Accounts"
description: "Set up username and password sign-in with no identity provider: provision accounts, sign in to get an API key, and refresh or end the session."
sidebar:
  order: 26
---

Local accounts give API keys to people without an identity provider (IdP). A
tenant admin provisions accounts with a username and a password. A user signs
in and gets a short-lived API key for that tenant. For OpenID Connect (OIDC),
see [Configure OIDC Single Sign-On](../configure-oidc-sso/). Local accounts
are a feature of `cloacina-server` with PostgreSQL only.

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

A username is unique in a tenant. The server keeps an argon2id hash of the
password. It never stores or logs the password text.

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
source address, in the database. At the limit, it locks that username or
address on all replicas, and answers `429` with a `Retry-After` header. For
the limits, see the `CLOACINA_LOGIN_THROTTLE_*` variables in
[Environment Variables](../../../reference/environment-variables/).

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
cannot sign in, and a refresh (see below) fails for it. The server also
revokes the keys of the account's sign-ins, so its sessions end at once, on
each server. When you enable the account again, those keys stay revoked.

A password reset does not revoke the current keys of the account. The UI
gives the same operations on the **Accounts** tab of the **Access** page
(`/access?tab=accounts`).

## 4. Refresh a session and end it

The keys of a sign-in expire after 15 minutes. Get a new key before the key
expires. Do not keep a long-lived credential.

```bash
# Check that the account is active, get a new key, revoke the old key
curl -X POST -H "Authorization: Bearer $KEY" http://localhost:8080/v1/auth/refresh

# Revoke the current key and clear the session
curl -X POST -H "Authorization: Bearer $KEY" http://localhost:8080/v1/auth/logout
```

The web UI refreshes the key of a signed-in session every 10 minutes. It does
not refresh a long-lived API key that a user pastes.

## People in many tenants

A key always has one tenant. A person who works in many tenants has one
account and one key in each tenant. The tenant switcher of the UI changes
between them. See the
[Security Model](../../../explanation/service/security-model/#multi-tenant-individuals).

## See also

- [Configure OIDC Single Sign-On](../configure-oidc-sso/): sign-in through an IdP.
- [Manage API Keys](../manage-api-keys/): long-lived keys that you create directly.
- [Security Model](../../../explanation/service/security-model/): the attribute-based access control (ABAC) layer and the session lifecycle.
