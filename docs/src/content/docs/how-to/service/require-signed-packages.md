---
title: "Require signed packages"
description: "Turn on fail-closed package-signature enforcement on cloacina-server: --require-signatures, the trusted keys of each tenant, the optional server-wide org, the audit trail, and recovery if you lock yourself out."
sidebar:
  order: 81
---

This procedure turns on package signature verification on a running
`cloacina-server`. After you set it up, the server refuses each package
upload that a key of its tenant does not sign. There is no soft failure.

For the threat model, see
[Security Model](../../../explanation/service/security-model/#package-signature-verification).

## Prerequisites

- A running `cloacina-server` with PostgreSQL. A SQLite deployment does not
  have the trusted-key store.
- An `admin` API key of each tenant that uploads, or a platform admin key.
- The server key `CLOACINA_SECRET_KEK`. To make one, see
  [Secrets](../manage-secrets/#prerequisites). With `--require-signatures`, the
  server does not start without it: it encrypts the
  [builder keys](../security/manage-builder-keys/) that sign the builds.
- An Ed25519 signing key. To make one, see [Package signing](../security/package-signing/#sign-and-publish-a-package-with-cloacinactl).

## How the server checks an upload

`--require-signatures` (`CLOACINA_REQUIRE_SIGNATURES`) turns on the
requirement for the full server. `--verification-org-id <UUID>`
(`CLOACINA_VERIFICATION_ORG_ID`) is optional: the server accepts a key that
the verification org trusts for all tenants.

The signature is the file `package.sig` in the archive.
`cloacinactl package pack --sign` writes it: an Ed25519 signature over the
package digest, which covers each file of the package.

The server looks for the key that made the signature in this order:

1. The trusted keys of the tenant in the path.
2. The trusted keys of the verification org, if the server has one.

The first list that holds the key as live decides. Each upload that fails
gets its own response:

| Response | The upload |
|---|---|
| `403 signature_required` | Has no `package.sig`, and the server requires signatures. |
| `400 malformed_signature` | Has a `package.sig` that is not a signature of 64 bytes. |
| `403 untrusted_signer` | Has a signature that no key of the two lists made. Or a file of the package changed after the signature. A key that only a different tenant trusts gets this response too. |
| `403 signer_revoked` | Has a signature from a key that a list holds as revoked, and no list holds as live. |
| `400 signature_field_removed` | Comes from a `cloacinactl` before 0.16.0, which sends the signature as a field of its own. Sign the package with release 0.16.0 or later. |

The server reads the keys again directly before it stores the package. Thus a
revoke during an upload also refuses the upload.

A different tenant does not accept a package signed for one tenant, unless
the verification org also trusts the key. For strict trust per tenant, do not
set `--verification-org-id`. A tenant with no trusted key then cannot upload.

A server without `--require-signatures` also verifies the signature of an
archive that has one. It refuses a signature from a key that it does not
know. On such a server, an upload with no signature passes.

### How the compiler checks a package

The compiler also checks the author, with the same two lists of keys. It makes
the check before it fetches a dependency or runs code of the package. It makes
the check again when it stores the build.

- The compiler builds no package of a revoked or unknown author. The build
  status is `failed`, and the build error gives the reason.
- A revoke during a build has the same result. The compiler does not store the
  build, and the version does not go into service.
- The compiler signs each build with the
  [builder key](../security/manage-builder-keys/) of the tenant. With
  `--require-signatures`, it stores no build without a signature.

A build that the server starts gets the settings and the trusted keys from the
server at its start. A revoke during such a build does not stop that build. The
load check of a server with `--require-signatures` then refuses the package.

Give a compiler that you run yourself the same settings as the server:
`--require-signatures` and, if the server has it, `--verification-org-id`. The
Helm chart does this for its compiler.

### How the server checks a package at load

With `--require-signatures`, the server verifies each package again when it
loads the package into a tenant. It loads packages at its start, and when the
compiler builds a new version. The package loads only when all these
conditions are true:

- The archive has a signature for the files of the package.
- The signer is a live trusted key of the tenant or of the verification org.

The server does not load a package that fails. The server log and the audit
log give the reason: `package.load.failure` with `missing_signature`,
`untrusted_signer`, `revoked_signer` or `invalid_signature`. Thus the server
does not load a package that came into the tables of the tenant by a path
other than the upload route.

**A revoke unloads the packages that the key signed, on all replicas.** On
each pass, the reconciler reads the time of the last revoke of a trusted key
of the tenant or of the verification org. When that time changes, it checks
again the loaded packages, the other current versions, and each replaced
version that an open execution uses. It does the same at the start of the
server. A package that the revoked key signed starts no new execution, in about two passes (10 seconds with the
default interval). Then:

- The server cancels its executions that have not ended (`Cancelled`; the
  error names the fingerprint of the key). This is the same cancel as
  `POST /executions/{exec_id}/cancel`. The server tells each agent to stop the
  tasks of these executions.
- Its schedules go with the unload.
- The server refuses that version permanently, with the build status
  `failed`. The build error, one `package.signer_revoked` audit row and one
  warning in the server log name the fingerprint.

When the database refuses one of these steps, or when the server stops before
them, the next pass does them. Until then, the executions stay open, and the
audit row has `cancelled_runs: null`. When the server cancels the executions
later, it writes one `package.revoked_runs_cancelled` audit row.

**Some task code runs on after the cancel.** A task marked `inline` runs to
its end on the agent. A task on an agent runs to its end or its time limit
when the server stops before it tells the agent. The server does not use the
results. To stop such code at once, stop the agent. For a task in the server
process, see [Cancel semantics](../../../reference/http-api/#cancel-semantics).

**A revoke stops each package that the key signed. This is by design.** A
package has one signature, and a second live key does not keep it in service.
After the revoke, sign the same version again with a live trusted key, and
upload it:

- When the files of the package are the same, the server replaces the archive
  and builds the version again. The version number stays the same.
- When a file changed, raise the version.

The server does not replace the archive of a version while the key that signed
it has trust. To change the key with no interruption, publish a new version
with the new key before the revoke. Without `--require-signatures`, a revoke
changes no loaded package.

**Packages uploaded before `--require-signatures` was on** have no signature,
unless the author signed them. At the first start with
`--require-signatures`, the server does not load them. Sign the same version
and upload it again, as after a revoke.

## Steps

### 1. Add the first trusted key of each tenant

You can add trusted keys before you turn on the requirement. Do this as the
tenant `admin`, or as a platform admin with `--tenant <tenant>`:

```sh
cloacinactl --profile prod trusted-key add --pem-file release-key.pub.pem --name release-key-v1
```

See [Package signing](../security/package-signing/#manage-a-tenants-trusted-keys-on-a-server).

### 2. (Optional) Set up a verification org

To accept one key set for all tenants (for example, a platform release key),
choose a verification org ID with `uuidgen`. Keep the value: it must stay the
same across server restarts. It is not a secret.

No route and no `cloacinactl` command manages the keys of the verification
org. To register them, write a short Rust program that calls
`cloacina::security::DbKeyManager::trust_public_key(org_id, …)` against the
database of the server. See the
[Package Signing API Reference](../../../reference/package-signing-api/).

### 3. Start the server with signatures required

Set the server key first. Keep a copy in your secret store, and use the same
value at each start and on each replica:

```sh
export CLOACINA_SECRET_KEK="$(openssl rand -base64 32)"
```

If the server already has a value, do not change it. Then start the server:

```sh
cloacinactl server start --bind 127.0.0.1:8080 --database-url "$DATABASE_URL" \
  --require-signatures
```

If you did step 2, also add `--verification-org-id "$VERIFICATION_ORG_ID"`.
For systemd and containers, set `CLOACINA_REQUIRE_SIGNATURES=true` in its
place. For the Helm chart, set `server.requireSignatures=true`, and set
`CLOACINA_SECRET_KEK` from a Secret in `server.extraEnv`.

If you run `cloacina-compiler` yourself, start it with the same flags.

### 4. Sign your packages when you publish them

```sh
cloacinactl --profile prod package publish ./my-workflow --sign release-key.pem
```

The server registers the package only after it verifies the signature. See
[Package signing](../security/package-signing/#sign-and-publish-a-package-with-cloacinactl).

### 5. Make sure that the requirement works

```sh
cloacinactl --profile prod package upload signed-workflow.cloacina
# expect: 201 Created
cloacinactl --profile prod package upload unsigned-workflow.cloacina
# expect: 403 signature_required
cloacinactl --profile prod package upload wrong-key-workflow.cloacina
# expect: 403 untrusted_signer
```

### 6. Look at the audit log

The server writes each verification to the structured audit log:

```sh
journalctl -u cloacina-server --since "10 minutes ago" \
  | grep -E "package\.load\.(success|failure)"
```

`package.load.success` and `package.load.failure` have the package and the
ID of the key list that held the signer. A failure also has the reason. The
load check of the runner of a tenant writes the same two events. For a signed
upload, the `package.upload` row of the [audit record](../security/audit-record/)
has `signer_fingerprint` and `signer_trusted_by_org`.

## Recovery: you turned on signatures with no trusted keys

**Symptom:** each package upload of a tenant returns `403 untrusted_signer`
or `403 signature_required`.

1. **Add a trusted key, with no restart.** The server reads the key lists at
   each upload. Do this as the tenant `admin` or as a platform admin:

   ```sh
   cloacinactl --profile prod trusted-key add --pem-file release-key.pub.pem --name release-key-v1
   ```

2. **Restart with `--require-signatures` off** (emergency only). Add a key,
   then turn the requirement on again.

:::caution
Do not keep a production server running without the requirement.
:::

The requirement applies to the full server. If some tenants must upload
packages with no signature, run a separate `cloacina-server` for them.

## See also

- [Package signing](../security/package-signing/): sign with `cloacinactl`, and manage trusted keys.
- [API Error Envelope](../../../reference/api-error-envelope/#403-forbidden): the full list of signature error codes.
- [HTTP API Reference](../../../reference/http-api/#post-v1tenantstenant_idworkflows): the upload route.
