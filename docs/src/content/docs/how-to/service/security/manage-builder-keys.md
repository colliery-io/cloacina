---
title: "Change the Builder Key of a Tenant"
description: "The key that signs the builds of a tenant: who makes it, when and how to change it, what a stolen key permits, and what to do when the server key is lost."
sidebar:
  order: 20
  label: "Builder Keys"
---

The compiler signs each build with an Ed25519 key, the **builder key**. Each
tenant has its own key, so a build of one tenant does not verify for a
different tenant. This is not the key of the publisher. For the keys that sign
a package, see [Package Signing](../package-signing/).

You have no work to do in normal operation. This page is for an operator who
changes a key, lost the server key, or runs a compiler without a server.

## Who makes the key

| How the builds run | Who makes the key | Where the private key is |
|---|---|---|
| The server starts the builds (`CLOACINA_TENANT_COMPILERS=true`) | The server | In the database, encrypted with `CLOACINA_SECRET_KEK` |
| The Helm chart runs the compiler (`compiler.enabled=true`) | The server | In the database, encrypted with `CLOACINA_SECRET_KEK` |
| You run `cloacina-compiler` yourself, with PostgreSQL or SQLite | The compiler | In its home folder, or in `CLOACINA_BUILDER_KEY` |

### The builds that the server starts

The server makes the key of a tenant when it makes the tenant. At each start,
it also makes a key for each tenant that has none. Two replicas that start at
the same time make one key.

The server needs `CLOACINA_SECRET_KEK`, the same server key as for
[secrets](../../manage-secrets/). Without it, the server makes no key and its
builds have no signature. The log of the server says so at start. A server with
[`--require-signatures`](../../require-signed-packages/) does not start
without it.

A build gets the key of its own tenant only. On Kubernetes, the key is in the
Secret `cloacina-compiler-db` of the tenant namespace. On Docker, it is in the
environment of the build container.

### The compiler of the Helm chart

The compiler signs with the key that the server keeps for its tenant. Before
the compiler starts, the init container `builder-key` of its pod writes that key
to a volume in memory. Thus each restart uses the same key. The chart renders no
key, so a tool that renders the chart without a cluster has no key to store.

- Set `CLOACINA_SECRET_KEK` from a Secret in `server.extraEnv`. Only the server
  and the init container get it. Never set it in `compiler.extraEnv`.
- To use a key of your own, put it in a Secret. Set
  `compiler.builderKey.existingSecret` and `compiler.builderKey.key`. The chart
  then renders no init container.

After you change the key of the tenant, restart the compiler:

```bash
kubectl rollout restart deployment/<release>-cloacina-server-compiler
```

### A compiler that you run yourself

The compiler makes a key at its first start and keeps it in the file
`builder-key-<tenant>` of its home folder. Only the user of the compiler can
read the file. The compiler writes only the public key to the database.

If the home folder does not stay, the compiler makes a new key at each start.
The old keys stay trusted, and the list of keys grows. To keep one key, use one
of these procedures.

**With a server:** write the key that the server keeps for the tenant to a file,
and give the file to the compiler. Run the first command where the server runs,
with its `DATABASE_URL` and its `CLOACINA_SECRET_KEK`:

```bash
cloacina-server builder-key export --tenant acme --output /run/cloacina/builder-key
cloacina-compiler --tenant-schema acme --builder-key-file /run/cloacina/builder-key
```

Only the user of the command can read the file. Without a
`CLOACINA_SECRET_KEK`, the file is empty, and the builds have no signature.

**Without a server:** give the compiler a key of your own:

1. Make a key:

   ```bash
   openssl rand -base64 32
   ```

2. Keep the key in your secret store.
3. Set it in the variable `CLOACINA_BUILDER_KEY` of the compiler.

Use a different key for each tenant. Do not give `CLOACINA_SECRET_KEK` to a
compiler: the code of a package can read the environment of the compiler.

## List the keys of a tenant

`cloacina-server builder-key` works on the database of the server. Run it where
the server runs, with the same `DATABASE_URL`:

```bash
cloacina-server builder-key list --tenant acme
```

Each line shows the ID, the type, the state, the time and the fingerprint of a
key. No command prints a private key. `builder-key export` writes one to a file.

| Type | Meaning |
|---|---|
| `current` | The server gives this key to the next build. |
| `former` | A change replaced this key. Its builds still verify. |
| `compiler` | A compiler that you run yourself holds this key. |

## Change the key

Change the key when a person who knows it leaves, when your policy tells you to,
or when a person took it. The packages that have a build continue to run, because
the old key stays trusted.

1. Make a new key:

   ```bash
   cloacina-server builder-key rotate --tenant acme
   ```

   The command needs the `CLOACINA_SECRET_KEK` of the server. The next build
   uses the new key. You do not have to start the server again.

2. To change the key of a compiler that you run yourself, stop the compiler.
   Remove the file `builder-key-<tenant>`, or set a new `CLOACINA_BUILDER_KEY`.
   Then start the compiler. If the compiler reads its key from a file of
   `builder-key export`, write the file again and start the compiler again.

## If a person takes a key

A person with the builder key of a tenant can sign a library as a build of that
tenant. The key gives no access to the database, so the person also needs a
right to write to the package tables of the tenant. The key does not sign for
a different tenant, does not sign a package as its publisher, and opens no
secret.

The code of a package runs in the same container as the compiler. Thus an
author who can publish to a tenant can read the builder key of that tenant.

1. Change the key. See [Change the key](#change-the-key). Restart each compiler
   that runs all the time and uses the old key. Until then, it signs new builds
   with the old key.
2. Publish a new version of each package whose build the old key signed.
3. List the keys and find the ID of the old key:

   ```bash
   cloacina-server builder-key list --tenant acme
   ```

4. Revoke the old key:

   ```bash
   cloacina-server builder-key revoke --tenant acme --key-id <ID>
   ```

   After this, the builds of the old key do not verify. The command refuses the
   current key.

Each `rotate`, each `revoke` and each `export` writes a row to the
[audit record](../audit-record/).

## If you lose or change the server key

The server cannot open the stored builder keys with a different
`CLOACINA_SECRET_KEK`. At the next start, it makes a new builder key for each
tenant and writes a warning to its log. The public keys do not need the server
key, so the packages that have a build continue to run.

A build that starts before that fails with a message that names
`CLOACINA_SECRET_KEK`. Start the server again, or use `builder-key rotate`.

## Restore a database

A restored database has the keys of the time of the backup. With the same
`CLOACINA_SECRET_KEK`, you have nothing to do. With a different one, see
[If you lose or change the server key](#if-you-lose-or-change-the-server-key).
The tenant trusts a key again that you revoked after the backup. Revoke it again.

## When a tenant goes

The delete of a tenant removes all its builder keys. A tenant that you make
again with the same name gets a new key.
