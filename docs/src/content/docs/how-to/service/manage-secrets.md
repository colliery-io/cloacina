---
title: "Manage Secrets"
description: "Create, rotate, list, and delete tenant secrets with cloacinactl or the web UI. You can only write values, and values never go on the command line."
sidebar:
  order: 26
---

A **secret** is a named set of fields in a tenant, for example
`db_prod = { host, user, password }`. The server encrypts it at rest. A
workflow refers to a secret by its name. This guide shows how to create,
rotate, list and delete secrets with `cloacinactl` and the web UI. For what a
secret is and how the server keeps the values out of logs, see
[Secrets](../../../explanation/service/secrets/). To declare and read a secret
in a workflow, see [Use Secrets in a Workflow](../../workflows/use-secrets/).

## Prerequisites

- `cloacinactl`, and a server that you can connect to, with a tenant
  **admin** key. Only an admin can manage secrets. Give `--server` and
  `--api-key` to each command, or save a profile. See
  [Use CLI Profiles](../use-cli-profiles/).
- Give `--tenant <name>` to each command. Without it, the commands use the
  tenant `public`.
- The server must have a key-encryption key (KEK). Set `CLOACINA_SECRET_KEK`
  on `cloacina-server` to exactly 32 bytes, in base64 or in hex:

  ```bash
  # base64 (the server accepts the two encodings)
  export CLOACINA_SECRET_KEK="$(openssl rand -base64 32)"
  # or hex
  export CLOACINA_SECRET_KEK="$(openssl rand -hex 32)"
  ```

  Do not change this key, and keep a backup of it. It encrypts the data key of
  each tenant. If you lose it, you cannot recover the secrets. If you change
  it, the secrets become unusable. If the variable is missing or not valid,
  each secret route returns `503`, and workflows cannot get secrets.

## Create a secret

Do not put values on the command line. A value there goes into the shell
history and the process table. Thus each `--field` (`-f`) gives a **source**
for its value:

| Form | Reads the value from |
|------|----------------------|
| `NAME=@path` | the file at `path` (the CLI removes one trailing newline) |
| `NAME=-` | standard input (only one field can use `-`) |
| `NAME` or `NAME=?` | an interactive prompt on standard input (the prompt text goes to stderr) |

The CLI rejects a literal `NAME=value`.

On a terminal the prompt does not show what you type. When standard input is
not a terminal (a pipe or a file), the prompt reads one line from it.

```bash
# password from a file, host and user from prompts
cloacinactl secret create db_prod \
  -f host -f user -f password=@/run/secrets/db_password \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY" --tenant acme

# one field from standard input
printf '%s' "$STRIPE_KEY" | cloacinactl secret create stripe -f api_key=- \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY" --tenant acme
```

A secret name is unique in the tenant. A second `db_prod` gets `409
Conflict`. The response contains **metadata only**: the field names and the
timestamps. It never contains the values.

## Rotate a secret

A rotation replaces all the fields of the secret. The next fire gets the new
value. An execution in progress keeps the copy that it already has. There is
no version history. You do not need to change code or an instance, because
workflows refer to the secret by its name.

```bash
cloacinactl secret rotate db_prod -f password=@/run/secrets/db_password_new \
  --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY" --tenant acme
```

## List and inspect

```bash
cloacinactl secret list --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY" --tenant acme
cloacinactl secret get db_prod --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY" --tenant acme
```

The two commands show only names, field names and timestamps. They **never
show values**. Add `--output json` for scripts.

## Delete a secret

```bash
cloacinactl secret delete db_prod --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY" --tenant acme
```

The CLI asks for a confirmation. To skip it in automation, add `--force`.

## From the web UI

The [embedded web UI](../deploy-the-web-ui/) has a **Secrets** page with the same
operations. You can create a named secret with field rows, rotate a secret and
delete a secret. Only an admin can use these operations.

The value inputs are write-only. A read never fills them. The rotate form shows
the known field names with empty values. Thus the UI never shows a value after
you create it.

## REST equivalents

The CLI calls these tenant endpoints. For the full details, see the
[HTTP API Reference](../../../reference/http-api/). All of them need a tenant
**admin** key. All of them return `503` when `CLOACINA_SECRET_KEK` is
missing. The reads return metadata only.

| Action | Method + path |
|--------|---------------|
| Create | `POST /v1/tenants/{tenant_id}/secrets` |
| List | `GET /v1/tenants/{tenant_id}/secrets` |
| Get metadata | `GET /v1/tenants/{tenant_id}/secrets/{name}` |
| Rotate | `PUT /v1/tenants/{tenant_id}/secrets/{name}` |
| Delete | `DELETE /v1/tenants/{tenant_id}/secrets/{name}` |

## See also

- [Secrets](../../../explanation/service/secrets/): encryption at rest, the
  guarantee that values do not leak, delivery to the fleet, and tenant
  authorization.
- [Use Secrets in a Workflow](../../workflows/use-secrets/): how to declare
  and read secrets, and how to bind them on an instance.
- [Environment Variables](../../../reference/environment-variables/):
  `CLOACINA_SECRET_KEK` and the other server settings.
