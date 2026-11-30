---
title: "Use CLI profiles"
description: "Manage named cloacinactl profiles in ~/.cloacina/config.toml: create, switch, API key schemes (env: / file: / raw), the order of precedence, and key rotation."
sidebar:
  order: 82
---

`cloacinactl` gets the server URL and the API key from **named profiles** in
`~/.cloacina/config.toml`. With profiles, one CLI can operate many servers
(a local server, a staging server, a production server). You do not have to
type the flags again for each command. This procedure shows the profile
commands, the API key schemes of profiles, the order of precedence, and how to
rotate keys.

## Prerequisites

- `cloacinactl`. See [Installing cloacinactl](../../install/).
- At least one API key for at least one server.

## Background

A profile is a `[profiles.<name>]` block in `~/.cloacina/config.toml`. If you
set `--home` (or `CLOACINA_HOME`), the file is `<home>/config.toml`. Each
block has two necessary fields: a server URL and an API key. A third field,
`tenant`, is optional. The top-level `default_profile = "<name>"` selects the
profile when the command line has no `--profile`.

The CLI finds the server, the key and the tenant in this order (the highest
precedence first):

1. The `--server`, `--api-key` and `--tenant` flags on the command line.
2. The profile of `--profile <name>`.
3. The profile of `default_profile`.
4. If none of these gives a server or a key, the command stops with an error.
   If none of these gives a tenant, the tenant is `public`.

The API key of a profile can use these schemes. See
[API Key Schemes](../../../reference/cli/#api-key-schemes).

| Scheme | Example | Behavior |
|---|---|---|
| Raw | `clk_a1b2c3...` | The API key itself, in the config file. |
| `env:VAR` | `env:CLOACINA_API_KEY` | The CLI reads the key from the environment variable when the command runs. |
| `file:PATH` | `file:/etc/cloacina/key` | The CLI reads the first line of the file that is not empty, when the command runs. |
| `keyring:NAME` | `keyring:prod` | Reserved. The CLI rejects it with an error. |

For production, use `env:` or `file:`. With these schemes, the config file
does not contain the key.

## Steps

### 1. Create a profile

The server URL is the second argument:

```sh
cloacinactl config profile set prod https://api.example.com \
  --api-key env:CLOACINA_PROD_KEY
```

This command writes a `[profiles.prod]` block to `~/.cloacina/config.toml`:

```toml
[profiles.prod]
server = "https://api.example.com"
api_key = "env:CLOACINA_PROD_KEY"
```

To also make it the default profile, add `--default`:

```sh
cloacinactl config profile set prod https://api.example.com \
  --api-key env:CLOACINA_PROD_KEY \
  --default
```

The top level of the config file then gets `default_profile = "prod"`. If the
profile exists, `profile set` replaces it.

### 2. Create more profiles

Do step 1 again for each server. Some examples:

```sh
# Staging: a key from a file
cloacinactl config profile set staging https://staging.example.com \
  --api-key file:/etc/cloacina/staging-key

# Local server: a raw key, for a single-user development machine
cloacinactl config profile set local http://127.0.0.1:8080 \
  --api-key clk_localdev_key_a1b2c3d4
```

### 3. List the profiles

```sh
cloacinactl config profile list
```

The list shows each profile name, its server URL, its tenant (`-` for none)
and its key. A `*` marks the default profile. The list shows `env:` and `file:` values as they are. For a
raw key, it shows only the first 4 and the last 4 characters.

### 4. Change the default profile

```sh
cloacinactl config profile use staging
# sets default_profile = "staging" in ~/.cloacina/config.toml
```

The subsequent commands without `--profile` use `staging`. To see the server
that the CLI uses, run `cloacinactl server status`. It shows the server URL
and whether `/health` answers.

### 5. Override the profile for one command

To use a different profile for one command:

```sh
cloacinactl --profile prod execution list
```

To use a different server for one command:

```sh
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
  manager. The next command uses it. This is useful in CI. A step before the
  job writes the key to a tmpfs path. The job runs, and the cleanup removes
  the file.

On a system with many users or shared home directories, use `file:`, not
`env:`. A user who can read the state of a process can read its environment
in `/proc/PID/environ`.

The CLI does not support the `keyring:` scheme. Until it does, the best
alternative is `file:` with a path on tmpfs.

## Recipes

### Change between a local server and a remote server in one shell

```sh
# The default is `prod`. One command for the local server:
cloacinactl --profile local workflow list

# Or make a shell alias for the session:
alias cloaca-local='cloacinactl --profile local'
cloaca-local server status
cloaca-local workflow list
```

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

A tenant admin works in one tenant. Add `--tenant` to `profile set`, and the
profile holds the tenant:

```sh
cloacinactl config profile set acme https://api.example.com \
  --api-key env:CLOACINA_ACME_KEY \
  --tenant tenant_acme \
  --default
```

The profile block then has `tenant = "tenant_acme"`. Each command that acts
on a tenant uses it, also `key create`, `key list` and `key revoke`:

```sh
cloacinactl workflow list
cloacinactl key list
```

To use a different tenant for one command, give `--tenant`. It replaces the
tenant of the profile:

```sh
cloacinactl --tenant tenant_globex execution list
```

A profile without a tenant uses `public`, unless the command has `--tenant`.
Keep the profile of a platform admin key without a tenant. With a tenant,
`key create`, `key list` and `key revoke` call the routes of that tenant, not
the global routes.

## Not in this procedure

- **The other parts of `~/.cloacina/config.toml`.** For the full schema
  (daemon settings, watch directories and more), see
  [CLI Reference: Configuration File](../../../reference/cli/#configuration-file).
- **How to create keys on the server.** See `cloacinactl key create` in the
  [CLI Reference](../../../reference/cli/#key), and
  [Manage API Keys](../manage-api-keys/).

## See also

- [CLI Reference: Global Flags](../../../reference/cli/#global-flags): the
  flags that select the profile, the server, the key and the tenant.
- [CLI Reference: API Key Schemes](../../../reference/cli/#api-key-schemes):
  the schemes in detail.
- [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/):
  profiles with tenant keys from start to end.
