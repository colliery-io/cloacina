---
title: "Use CLI profiles"
description: "Manage named cloacinactl profiles in ~/.cloacina/config.toml: create, switch, API key schemes (env: / file: / raw), the order of precedence, and key rotation."
sidebar:
  order: 82
---

`cloacinactl` gets the server URL and the API key from **named profiles** in
`~/.cloacina/config.toml` (`<home>/config.toml` with `--home` or
`CLOACINA_HOME`). With profiles, one CLI can operate many servers, and you do
not type the flags again for each command.

## Prerequisites

- `cloacinactl`. See [Installing cloacinactl](../../install/).
- At least one API key for at least one server.

## Background

A profile is a `[profiles.<name>]` block with a server URL, an API key and,
optionally, a `tenant`. The `--server`, `--api-key` and `--tenant` flags win
over the profile of `--profile`, which wins over the top-level
`default_profile`. If none of these gives a server or a key, the command stops
with an error. If none of these gives a tenant, the tenant is `public`.

The API key can be raw (`clk_…`), `env:VAR` or `file:PATH`. See
[API Key Schemes](../../../reference/cli/#api-key-schemes). For production,
use `env:` or `file:`, so that the config file does not contain the key.

## Steps

### 1. Create a profile

The server URL is the second argument:

```sh
cloacinactl config profile set prod https://api.example.com \
  --api-key env:CLOACINA_PROD_KEY
```

This command writes a `[profiles.prod]` block. To also make it the default
profile, add `--default`. If the profile exists, `profile set` replaces it.

### 2. Create more profiles

Do step 1 again for each server, for example with
`--api-key file:/etc/cloacina/staging-key`.

### 3. List the profiles

```sh
cloacinactl config profile list
```

The list shows each profile name, its server URL and its key. A `*` marks the
default profile. The list shows `env:` and `file:` values as they are. For a
raw key, it shows only the first 4 and the last 4 characters.

### 4. Change the default profile

```sh
cloacinactl config profile use staging
# sets default_profile = "staging" in ~/.cloacina/config.toml
```

To see the server that the CLI uses, run `cloacinactl server status`.

### 5. Override the profile for one command

```sh
cloacinactl --profile prod execution list
cloacinactl --server https://other.example.com --api-key env:OTHER_KEY tenant list
```

### 6. Delete a profile

```sh
cloacinactl config profile delete staging
# removes [profiles.staging] from ~/.cloacina/config.toml.
# If the profile was the default, the command also clears default_profile.
```

## Key rotation

With the `env:` and `file:` schemes, you can **rotate a key without a change
to the config file**:

- **`env:`**: change the variable in your shell startup file, systemd unit or
  container environment. The next `cloacinactl` command uses the new value.
- **`file:`**: write the new key to the file, for example from your secret
  manager. The next command uses it.

On a system with many users or shared home directories, use `file:`, not
`env:`. A user who can read the state of a process can read its environment
in `/proc/PID/environ`.

The CLI refuses the `keyring:` scheme. Use `file:` with a path on tmpfs.

## Recipes

### Use a CI profile that gets its key from a CI secret

```yaml
# .github/workflows/deploy.yml
- name: Deploy workflow package
  env:
    CLOACINA_API_KEY: ${{ secrets.CLOACINA_API_KEY }}
  run: |
    cloacinactl config profile set ci https://api.example.com \
      --api-key env:CLOACINA_API_KEY \
      --default
    cloacinactl package publish ./my-workflow
```

The config file contains only `env:CLOACINA_API_KEY`, not the key. On a hosted
runner, the config file (in the `$HOME` of the runner) goes away with the
runner at the end of the job.

### Store the tenant in the profile

Add `--tenant` to `profile set`, and the profile holds the tenant
(`tenant = "tenant_acme"`):

```sh
cloacinactl config profile set acme https://api.example.com \
  --api-key env:CLOACINA_ACME_KEY --tenant tenant_acme --default
```

Each command that acts on a tenant uses it, also `key create`, `key list` and
`key revoke`. `--tenant` on one command replaces it. A profile without a
tenant uses `public`, unless the command has `--tenant`. Keep the profile of a
platform admin key without a tenant. With a tenant, the key commands call the
routes of that tenant, not the global routes. `profile list` shows the tenant
of each profile (`-` for none).

## See also

- [CLI Reference: Global Flags](../../../reference/cli/#global-flags): the
  flags that select the profile, the server, the key and the tenant.
- [Manage API Keys](../manage-api-keys/): create keys on the server.
- [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/):
  profiles with tenant keys from start to end.
