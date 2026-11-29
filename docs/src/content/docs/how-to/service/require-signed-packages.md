---
title: "Require signed packages"
description: "Turn on fail-closed package-signature enforcement on cloacina-server: --require-signatures, the trusted keys of each tenant, the optional server-wide org, the audit trail, and recovery if you lock yourself out."
sidebar:
  order: 81
---

This procedure turns on package signature verification on a running
`cloacina-server`. After you set it up, the server refuses each package
upload that a key of its tenant does not sign. There is no soft failure: the
server refuses each upload that does not verify.

For the threat model (what this protects against, and what it does not),
see [Security Model](../../../explanation/service/security-model/#package-signature-verification).

## Prerequisites

- A running `cloacina-server` with PostgreSQL. A SQLite deployment does not
  have the trusted-key store.
- An `admin` API key of each tenant that uploads, or a platform admin key.
- An Ed25519 signing key. To make one, see [Package signing](../security/package-signing/#sign-and-publish-a-package-with-cloacinactl).

## Background

| Flag | Env var | Purpose |
|---|---|---|
| `--require-signatures` | `CLOACINA_REQUIRE_SIGNATURES` | On or off. When on, the server verifies the signature of each package upload before it registers the package. |
| `--verification-org-id <UUID>` | `CLOACINA_VERIFICATION_ORG_ID` | Optional. The verification org: the server accepts a key that this org trusts for all tenants. |

There is no soft failure. The server refuses an upload with no signature,
and an upload that a key with no trust signs.

### How the server checks an upload

The signature comes with the archive. It is the `signature` field of the
upload to `/v1/tenants/{tenant_id}/workflows`, next to the `file` field. It
is a detached signature: Ed25519 over the SHA-256 of the archive. It is the
content of the `.sig` file that `cloacinactl package pack --sign` writes.
`cloacinactl package publish --sign` and `package upload` send it.

The server verifies the signature against the bytes of the same request.
Then it looks for the signer in this order:

1. **The trusted keys of the tenant in the path.** The tenant `admin`
   manages them with `cloacinactl trusted-key`.
2. **The trusted keys of the verification org**, if the server has `--verification-org-id`.
   The operator manages them.

The first list that holds the key of the signer as live decides. Each
upload that fails gets its own response:

| Response | The upload |
|---|---|
| `403 signature_required` | Has no `signature` field, and the server requires signatures. |
| `400 malformed_signature` | Has a `signature` field that is not a detached signature, or that has a format the server does not know. |
| `403 package_tampered` | Has a signature for different bytes. |
| `403 untrusted_signer` | Has a signature from a key that neither list holds. A key that only a different tenant trusts gets this response too. |
| `403 signer_revoked` | Has a signature from a key that a list holds as revoked, and no list holds as live. |
| `403 invalid_signature` | Names a trusted key, but the signature does not verify with that key. |

The results of this order:

- A different tenant does not accept a package signed for one tenant. The
  exception is a signer key that the verification org also trusts.
- The verification org trusts its keys for all tenants. For strict trust per
  tenant, do not set `--verification-org-id`.
- `--require-signatures` with no `--verification-org-id` is a valid setup.
  Each tenant trusts only its own keys. A tenant with no key cannot upload.

A server without `--require-signatures` also verifies a signature that it
gets, and refuses a bad one. On such a server, an upload with no signature
passes.

### Where the server stores the signature

The server stores the signature of an accepted upload in the schema of the
tenant, in `package_signatures`, next to the package. The `org_id` of the
row identifies the key list that held the signer: the list of the tenant,
or the verification org. Two tenants that upload the same bytes each need a
signature, and each keep their own row. A second upload of the same bytes
with the same key replaces the row.

### How the server checks a package at load

With `--require-signatures`, the server verifies each package again when it
loads the package into a tenant. This occurs at the start of the server,
and when the compiler builds a new version. The package loads only when all
these conditions are true:

- The server has a signature row for its bytes, for the tenant or for the
  verification org.
- The signer is a live trusted key of one of the two. The server looks at
  the tenant first.
- The signature verifies.

The server does not load a package that fails. The server log and the audit
log give the reason: `package.load.failure` with `missing_signature`,
`untrusted_signer`, `revoked_signer` or `invalid_signature`.

The results:

- The server does not load a package that came into the tables of the
  tenant by a path other than the upload route.
- **A revoke unloads the packages that the key signed, on all replicas.**
  On each pass, the reconciler reads the time of the last revoke of a
  trusted key of the tenant or of the verification org. When that time
  changes, it checks the loaded packages again.
- After the revoke, a package whose only valid signature came from the
  revoked key starts no new execution. This occurs in about two passes (10
  seconds with the default interval), with no restart. Then:
  - The server cancels its executions that have not ended (`Cancelled`; the
    error names the fingerprint of the key).
  - Its schedules go with the unload.
  - The server refuses that version permanently: build status `failed`, the
    fingerprint in the build error, and one `package.signer_revoked` audit
    row.
- A package with a different valid signature from a live trusted key
  continues to run.
- **A revoke stops that package. This is by design.** Before you revoke,
  upload the package again with a signature from a live trusted key, so
  that it has a second valid signature. Or publish a new version after the
  revoke. See [Package signing](../security/package-signing/#manage-a-tenants-trusted-keys-on-a-server).
- **Packages uploaded before `--require-signatures` was on** have no
  signature row, unless they came with a signature. At the first start with
  `--require-signatures`, the server does not load them. Publish them with a
  signature first. A server without `--require-signatures` verifies and
  stores a signature that it gets.

## Steps

### 1. Add the first trusted key of each tenant

You can add trusted keys before you turn on the requirement. Do this as the
tenant `admin`, or as a platform admin with `--tenant <tenant>`:

```sh
cloacinactl --profile prod trusted-key add --pem-file release-key.pub.pem --name release-key-v1
cloacinactl --profile prod trusted-key list
```

`add` takes a PEM file (`--pem-file`), or the raw 32-byte public key as 64
hexadecimal characters (`--public-key`). See [Package signing](../security/package-signing/#manage-a-tenants-trusted-keys-on-a-server).

### 2. (Optional) Set up a verification org

To accept one key set for all tenants (for example, a platform release key),
choose a verification org id and trust the keys in it:

```sh
export VERIFICATION_ORG_ID="$(uuidgen)"
echo "$VERIFICATION_ORG_ID"
# e.g. 12345678-1234-1234-1234-123456789abc
```

Keep this value in a durable location. It must stay the same across server
restarts. It is a configuration constant, not a secret: it is an opaque id,
and the trust is in the keys that you register against it.

No route and no `cloacinactl` command manages the keys of the verification
org. To register them, write a short Rust program. It calls
`cloacina::security::DbKeyManager::trust_public_key(org_id, …)` against the
database of the server. See [Package signing](../security/package-signing/)
for the API.

For strict trust per tenant, skip this step.

### 3. Start the server with signatures required

```sh
cloacinactl server stop   # if currently running
cloacinactl server start \
  --bind 127.0.0.1:8080 \
  --database-url "$DATABASE_URL" \
  --require-signatures
```

If you did step 2, also add `--verification-org-id "$VERIFICATION_ORG_ID"`.

You can also use env vars. This is the better method for systemd and
container deployments:

```sh
export CLOACINA_REQUIRE_SIGNATURES=true
export CLOACINA_VERIFICATION_ORG_ID="$VERIFICATION_ORG_ID"   # only with a verification org
cloacinactl server start --bind 127.0.0.1:8080 --database-url "$DATABASE_URL"
```

### 4. Sign your packages when you publish them

Sign with the private key of a key pair whose public key the tenant trusts.
The key is a file on the machine of the publisher. The server never gets it.

```sh
cloacinactl --profile prod package publish ./my-workflow --sign release-key.pem
```

You can also sign when you pack, and upload later. `pack --sign` writes
`my-workflow.cloacina.sig` next to the archive, and `upload` sends it:

```sh
cloacinactl package pack ./my-workflow --out my-workflow.cloacina --sign release-key.pem
cloacinactl --profile prod package upload my-workflow.cloacina
```

The server then does these steps:

1. It verifies the signature against the uploaded bytes.
2. It looks for the signer in the trusted keys of the tenant, then in the
   verification org.
3. It stores the signature.
4. It registers the package, only if the earlier steps are successful.

For the key file, see [Package signing](../security/package-signing/#sign-and-publish-a-package-with-cloacinactl).

### 5. Make sure that the requirement works

**Successful upload:**

```sh
cloacinactl --profile prod package upload signed-workflow.cloacina
# expect: 201 Created + package metadata
```

**Failed upload (an archive with no signature file next to it):**

```sh
cloacinactl --profile prod package upload unsigned-workflow.cloacina
# expect: HTTP 403 with code "signature_required"
```

**Failed upload (signed by a key that the tenant does not trust):**

```sh
cloacinactl --profile prod package upload wrong-key-workflow.cloacina
# expect: HTTP 403 with code "untrusted_signer"
```

**Failed upload (signed by a key that the tenant revoked):**

```sh
cloacinactl --profile prod package upload revoked-key-workflow.cloacina
# expect: HTTP 403 with code "signer_revoked"
```

For the full list of the signature error codes, see [API Error Envelope](../../../reference/api-error-envelope/#403-forbidden).

### 6. Look at the audit log

The server writes each verification, successful or failed, to the
structured audit log. Search the server logs:

```sh
journalctl -u cloacina-server --since "10 minutes ago" \
  | grep -E "package\.load\.(success|failure)"
```

The audit events are:

- `package.load.success` for a successful upload. It has the package path
  and the id of the key list that held the signer (the tenant, or the
  verification org).
- `package.load.failure` for a failed upload. It has the same data and the
  reason (`invalid_signature`, `signature_required`, and others).
- The same two events for the load check of the runner of a tenant. These
  have the package name and version.
- `verification.success` and `verification.failure` from the library-level
  verification calls. For the full list, see the
  [Package Signing API Reference](../../../reference/package-signing-api/).

For a signed upload, the `package.upload` row of the
[audit record](../../../reference/http-api/#audit) of the tenant has
`signer_fingerprint` and `signer_trusted_by_org`.

## Recovery: you turned on signatures with no trusted keys

**Symptom:** Each package upload of a tenant returns `403 untrusted_signer`,
because the tenant trusts no key. Or it returns `403 signature_required`,
because the upload has no signature.

**Recovery options, safest first:**

1. **Add a trusted key, with no restart.** The server reads the key lists
   at each upload. Do this as the tenant `admin` or as a platform admin:

   ```sh
   cloacinactl --profile prod trusted-key add --pem-file release-key.pub.pem --name release-key-v1
   ```

   The next uploads of packages that this key signs are successful.

2. **Restart with `--require-signatures` off** (emergency only). This
   removes the requirement fully. Add a key, then turn the requirement on
   again.

:::caution
Do not keep a production server running without the requirement.
:::

```sh
cloacinactl server stop
unset CLOACINA_REQUIRE_SIGNATURES
cloacinactl server start --bind ... --database-url "$DATABASE_URL"
# add the key, then:
cloacinactl server stop
export CLOACINA_REQUIRE_SIGNATURES=true
cloacinactl server start ...
```

## Not in this guide

- **The key file and the library-side signing API.** See [Package signing](../security/package-signing/).
- **Key rotation.** A tenant can trust many keys. Add the new key
  (`cloacinactl trusted-key add`), and sign with it. Then revoke the old key
  (`cloacinactl trusted-key revoke`). See [Package signing](../security/package-signing/#rotate-signing-keys).
- **Signing requirements per tenant.** The trusted keys are per tenant, but
  the requirement (`--require-signatures`) applies to the full server. If
  some tenants must upload packages with no signature, run a separate
  `cloacina-server` for them.
- **Upload from the web UI.** The upload form takes the `.sig` file of the
  package next to the archive, and sends it as the `signature` field. The
  UI does not sign. Sign with `cloacinactl package pack --sign` first. See
  [Package signing](../security/package-signing/#upload-a-signed-package-in-the-web-ui).
- **Signing by the compiler.** `cloacina-compiler` does not sign the
  artifacts that it builds. The package author signs the package before the
  upload.

## See also

- [Security Model](../../../explanation/service/security-model/#package-signature-verification): the reasons and the threat model.
- [Package signing](../security/package-signing/): how to sign with `cloacinactl`, and the library-side API.
- [Security: local development](../security/local-development/): how to test a signing setup on your machine.
- [API Error Envelope](../../../reference/api-error-envelope/#403-forbidden): the full list of signature error codes.
- [HTTP API Reference](../../../reference/http-api/#post-v1tenantstenant_idworkflows): the upload route.
