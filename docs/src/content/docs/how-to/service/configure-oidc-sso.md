---
title: "Configure OIDC Single Sign-On"
description: "Connect an OIDC identity provider to cloacina-server: discovery, the allowlist from identity to tenant, the browser sign-in, and memberships in many tenants."
sidebar:
  order: 27
---

Your operators can sign in through an identity provider (IdP), for example
Keycloak, Okta, Auth0 or Dex. For this, configure `cloacina-server` as an
OpenID Connect (OIDC) relying party. An allowlist maps each sign-in to one or
more `{tenant, role}` memberships. For each tenant, the server makes an API
key. For sign-in without an IdP, see
[Configure Local Accounts](../configure-local-accounts/).

## Prerequisites

- A running `cloacina-server`, and access to its environment variables.
- A client registered at an OIDC provider. You need these items:
  - The issuer URL.
  - The client ID, and the client secret of a confidential client.
  - A registered redirect URI `http(s)://<server>/v1/auth/callback`.
- The provider must have standard discovery
  (`/.well-known/openid-configuration`) and a JSON Web Key Set (JWKS)
  endpoint.

## 1. Configure the relying party

Set these environment variables on the server. OIDC is on only when the server
has all three:

- `CLOACINA_OIDC_ISSUER`: the issuer URL of the provider.
- `CLOACINA_OIDC_CLIENT_ID`: the registered client ID. Set
  `CLOACINA_OIDC_CLIENT_SECRET` for a confidential client.
- `CLOACINA_OIDC_REDIRECT_URI`: a redirect URI that you registered at the
  provider, for example `https://cloacina.example.com/v1/auth/callback`.

Also set `CLOACINA_OIDC_MAP` (the allowlist, next section) and
`CLOACINA_OIDC_SUCCESS_REDIRECT`, the connect URL of the web UI (for example
`https://cloacina.example.com/connect`). Without the redirect, the callback
returns the memberships as JSON. For the scopes, the session time limit and
the group check interval, see
[Environment Variables](../../../reference/environment-variables/#authentication-oidc--sso).

The server runs discovery one time at start. If discovery fails, the server
turns off OIDC and continues to start, and the OIDC routes return `501`.
API keys and local accounts continue to work. If your IdP rotates its signing
keys, restart the server, so that it runs discovery again.

## 2. Map identities to tenants (the allowlist)

`CLOACINA_OIDC_MAP` is an allowlist. A `;` separates the rules. The platform
operator owns this setting. Each rule is `<match>=<tenant>:<role>`. `<match>`
is one of these:

- `group:<name>`: the identity is a member of this group (from the `groups`
  claim).
- `domain:<example.com>`: the email of the identity is in this domain, and the
  provider says that it verified the email. See
  [What a `domain:` rule needs](#what-a-domain-rule-needs).
- `sub:<subject>`: the subject is the same as `<subject>`.

`<tenant>` is a tenant name. `<role>` is `read`, `write` or `admin`.

```
CLOACINA_OIDC_MAP="group:acme-admins=acme:admin;group:acme-eng=acme:write;domain:acme.com=acme:read"
```

A rule can have a third field: `<match>=<tenant>:<role>:<max_priority>`. It
is the highest [priority](../../../explanation/priority/) that a sign-in of
this rule can set, from 0 to 10. Without it, the default of the role applies
(`write` 5, `admin` 0). At each start of an execution, the server applies the
current rule to the person who set up the package or the schedule. Thus a changed rule applies to these executions after the rolling
restart. You do not need to publish again.

```
CLOACINA_OIDC_MAP="group:acme-oncall=acme:write:2;group:acme-eng=acme:write"
```

The server does not start if a rule does not have this shape, or has a role
or a third field that is not valid. The error quotes the rule.

### What a `_` rule grants

`<tenant>` can be `_`. The key of such a rule has **no tenant**, and no OIDC
rule sets `is_admin`. For all roles, this key can sign in, read
`GET /v1/auth/whoami`, refresh and sign out, and nothing more. For the
`public` tenant, write `public`, not `_`. See
[A key with no tenant](../../../explanation/service/security-model/#a-key-with-no-tenant).

The server rejects an identity that matches **no** rule (`403`). The server
reads the rules in order. **For each tenant, the first rule that matches
applies.** An identity that matches rules for many tenants gets all of these
tenants. See [Memberships in many tenants](#memberships-in-many-tenants).

> An IdP user with a static password (for example, in a Dex demo) often has
> no `groups` claim. In this case, use a `domain:` rule. Use `group:` rules
> for real IdPs that send groups.

### What a `domain:` rule needs

A `domain:` rule matches only when the ID token has `email_verified: true`. An
identity with `email_verified: false`, or with no `email_verified` claim,
matches no `domain:` rule. If no `group:` or `sub:` rule matches it, the
server rejects the sign-in (`403 identity_not_mapped`). The server also logs a
warning with the subject.

Some providers let a person set an email address that the provider did not
check. Before you write a `domain:` rule, make sure that your provider:

- sends the `email` and `email_verified` claims in the ID token for the
  `email` scope.
- sets `email_verified` to `true` only for an address that it checked.

Dex sets `email_verified: true` for its users with a static password. If a
provider sends no `email_verified` claim, use `group:` or `sub:` rules.

`group:` and `sub:` rules do not read the email.

## 3. The sign-in flow

The user selects **Continue with SSO** in the web UI, or opens
`GET /v1/auth/oidc/login`. After the sign-in at the IdP, the server validates
the ID token and makes one key for each membership. It sends the browser to
`CLOACINA_OIDC_SUCCESS_REDIRECT` with the keys in the URL fragment. A browser
never sends a fragment to a server, so no log contains the keys. The server
keeps the state of a sign-in in PostgreSQL for 10 minutes, so the callback can
go to any replica. You do not need sticky sessions.

## 4. Refresh, group changes and map changes

A key from a sign-in expires after 15 minutes. The UI refreshes it with
`POST /v1/auth/refresh`. The sign-in session has an absolute time limit,
`CLOACINA_OIDC_SESSION_MAX_AGE_S`. After this limit, the user must sign in
through the IdP again.

The server keeps the claims of the sign-in (`sub`, `email`, `email_verified`,
`groups`) with the session. At each refresh, the server applies the **current**
allowlist to these claims:

- If a rule now gives a lower (or higher) role, the new key gets that role.
- If the identity no longer maps to a tenant, the session of that tenant
  ends. The refresh gets `401`, and the server revokes the key.

**Group changes at the IdP.** The IdP can give a refresh token at sign-in. If
it gives one and you set `CLOACINA_SECRET_KEK`, the server keeps the token. The
server encrypts it with AES-256-GCM and binds it to the sign-in.

One time in each `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S`, a refresh sends the
token to the token endpoint of the IdP. The server then reads the groups again,
from the new ID token or from the userinfo endpoint. If a person leaves a
group, the person loses the role at the first refresh after the next check.
This occurs in the interval plus 15 minutes.

- If the IdP refuses the refresh token, the session ends.
- If the server cannot get to the IdP, the session keeps its last claims. The
  server logs a warning and tries again after the next interval.
- If the IdP gives no refresh token, or if you did not set `CLOACINA_SECRET_KEK`,
  the server reads the groups only at sign-in. Some IdPs give a refresh token
  only with the `offline_access` scope in `CLOACINA_OIDC_SCOPES`. Without the
  token, the session time limit is the maximum time until a group removal
  applies.

Not all IdPs put `groups` in a refreshed ID token or in userinfo. Make sure
that your IdP does this before you use the group check.

**Changes to the allowlist.** The server reads `CLOACINA_OIDC_MAP` at start.
To change it with no downtime, do a rolling restart. The live sessions use the
new map at their next refresh (in 15 minutes at most). If the new map is not
valid, the new server does not start.

Sessions that do not have stored claims keep their role until their time
limit.

## Memberships in many tenants

When the allowlist maps an identity to more than one tenant, the server makes
one key for each tenant. The UI then shows a tenant picker, and the tenant
switcher gives the other tenants. See the
[Security Model](../../../explanation/service/security-model/#multi-tenant-individuals).

## Try it locally

The demo stack of the repository contains a **Dex** issuer, and the server uses
it. For a full procedure, see `docker/AUTH_DEMO.md`. It gives the
`/etc/hosts` line that a browser needs, the demo allowlist and the tenant
picker.

## See also

- [Configure Local Accounts](../configure-local-accounts/): sign-in without an IdP.
- [Security Model](../../../explanation/service/security-model/): attribute-based access control (ABAC), identity providers and the session lifecycle.
- [Manage API Keys](../manage-api-keys/): keys that you create directly.
