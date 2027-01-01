---
title: "Sign and Verify Workflow Packages"
sidebar:
  order: 10
  label: "Package Signing"
---

Cloacina can sign workflow packages with Ed25519 keys. A signature lets you
find changes to a package and verify who made it. This guide tells you how to
sign and publish a package with `cloacinactl`, and how to manage the keys
that a tenant trusts on a server.

For more information, see these pages:

- For the **trust model, and why signatures are optional**, see [Security Model](../../../../explanation/service/security-model/#signing-keys-and-the-trust-model).
- For the **library API** (sign, verify and rotate keys from Rust code, the signature format, the error variants), see [Package Signing API Reference](../../../../reference/package-signing-api/).
- To **make the server refuse an upload with no signature**, see [Require signed packages](../../require-signed-packages/).
- For the **key that signs the builds of a tenant**, see [Builder Keys](../manage-builder-keys/).

## Development needs no keys

By default, Cloacina does not require signatures. A server without
`--require-signatures` accepts an upload with no signature, so development
and tests need no keys. If a signature file is next to the archive,
`package upload` sends it, and each server verifies a signature that it gets.

## Sign and publish a package with cloacinactl

The publisher signs on its own machine, with a private key in a file. The server gets the archive and the signature, never the private key. The tenant trusts the public key of the pair.

**1. Make a key pair.** The signing key is an unencrypted Ed25519 private key in PKCS#8 PEM. OpenSSL can write one:

```sh
openssl genpkey -algorithm ed25519 -out release-key.pem
chmod 600 release-key.pem
openssl pkey -in release-key.pem -pubout -out release-key.pub.pem
```

The permissions of the file protect the key. On Unix, `cloacinactl` refuses a key file that the group or other users can read. Keep the file out of the package source and out of version control. In CI, write the key from the secret store to a file with mode `600`. Keep the file only for the time of the job.

**2. Make the tenant trust the public key.** Do this one time for each signing key, with a tenant `admin` key:

```sh
cloacinactl trusted-key add --pem-file release-key.pub.pem --name release-key-v1
```

**3. Sign and publish.** `publish --sign` builds, packs and signs the archive. Then it uploads the archive with the signature:

```sh
cloacinactl package publish ./my-package --sign release-key.pem
```

You can also sign in one step and upload in a different step. `pack --sign` writes the signature next to the archive, as `<archive>.sig`. If that file exists, `upload` sends it with the archive:

```sh
cloacinactl package pack ./my-package --out my-package.cloacina --sign release-key.pem
cloacinactl package upload my-package.cloacina
```

To send a signature file from a different path, use `upload --signature <SIG_FILE>`. The signature file is public. It holds the hash of the archive, the fingerprint of the key and the signature. Do not change the archive after you sign it. `upload` refuses a signature file that is for different bytes.

The server verifies the signature against the trusted keys of the tenant, then against the keys of the server-wide verification org, if the operator set one. For the answers to a refused upload, see [Require signed packages](../../require-signed-packages/#how-the-server-checks-an-upload).

The Rust, Python and TypeScript clients can also send the text of the `.sig` file:

- Rust: `upload_workflow_signed(package, signature, tenant)`
- Python: `upload_workflow(package, tenant, signature=...)`
- TypeScript: `uploadWorkflow(pkg, tenant, signature)`

## Upload a signed package in the web UI

The web UI does not sign. First sign with `cloacinactl package pack --sign`, so that the archive and its `.sig` file are in the same folder.

1. Open **Workflows**, then **Upload package**.
2. Select the `.cloacina` archive.
3. Select its signature file, `<archive>.sig`.
4. Select **Upload**.

With no signature file, the form sends only the archive. A server that requires signatures refuses that upload. A refused upload shows `Upload refused:` with the code, what to do, and the message of the server. The codes are in [Require signed packages](../../require-signed-packages/#how-the-server-checks-an-upload).

## Manage a tenant's trusted keys on a server

A trusted key is an Ed25519 public key. An upload to a tenant passes the signature check when its signer is a live trusted key of that tenant, or of the server-wide verification org.

A tenant `admin` key manages the keys of its tenant. A platform admin key manages the keys of each tenant: name the tenant with `--tenant`. The server refuses the `read`, `write` and `agent` roles.

**Add a key** from a PEM file, or from the raw key as 64 hexadecimal characters:

```sh
cloacinactl trusted-key add --pem-file release-key.pub.pem --name release-key-v1
cloacinactl trusted-key add --public-key 3b6a27bc...29da29 --name ci
```

The answer has the `id` of the key and its `fingerprint` (the SHA-256 of the public key). A tenant holds a key only one time. If the tenant already has the key, live or revoked, the server refuses the add with `409 trusted_key_exists`.

**List the keys.** A revoked key stays in the list, with `revoked: true` and its `revoked_at` time:

```sh
cloacinactl trusted-key list
```

**Revoke a key** with its ID:

```sh
cloacinactl trusted-key revoke 7c9e6679-7425-40de-944b-e07fc1f90ae7
```

A revoke has an effect at the next upload, because the server does not cache keys. The server refuses an upload that the key signed, with `403 signer_revoked`. You cannot add a revoked key again: trust a new key. If the server-wide verification org also trusts a key that the tenant revoked, the key continues to pass.

:::caution
With `--require-signatures`, a revoke also stops the loaded packages whose only valid signature the key made, on all replicas, in about 10 seconds. Their executions end `Cancelled`, each agent stops their tasks, and the server refuses that version permanently. Plan the revoke before you do it. See [How the server checks a package at load](../../require-signed-packages/#how-the-server-checks-a-package-at-load).
:::

A revoke of a key of the server-wide verification org has an effect on each tenant whose packages the key signed. A tenant can also trust the keys of a child org through a trust ACL (access control list). A revoke of such a key, or of the trust ACL, has the same effect. To bring back a refused package, publish a new version with a signature from a key that the tenant trusts.

Over HTTP, the same operations are `POST`, `GET` and `DELETE` on `/v1/tenants/{tenant_id}/trusted-keys`. See the [HTTP API Reference](../../../../reference/http-api/#trusted-keys). Each add and each revoke writes a row to the [audit record](../audit-record/) (`trusted_key.add`, `trusted_key.revoke`).

## Rotate signing keys

1. Make a new key pair, and add its public key to the tenant with `cloacinactl trusted-key add`.
2. Change CI to sign new packages with the new key.
3. During the change, the old and the new signatures both verify, because the tenant trusts the two keys.
4. Publish again each loaded package that only the old key signed.
5. Revoke the old trusted key with `cloacinactl trusted-key revoke`.

## Sign from Rust code

To sign with a private key in a file, do as `cloacinactl package pack --sign` does:

```rust
use std::path::Path;
use cloacina::crypto::decode_private_key_pem;
use cloacina::security::DetachedSignature;

let private_key = decode_private_key_pem(&std::fs::read_to_string("release-key.pem")?)?;
let detached = DetachedSignature::sign(&std::fs::read(&package_path)?, &private_key)?;
detached.write_to_file(Path::new("my-package.cloacina.sig"))?;
```

An embedded runner verifies packages at load with
`DefaultRunnerConfig::builder().require_signatures(true)`. For signing keys
in the database (`DbKeyManager`, `DbPackageSigner`), trust ACLs and
`verify_package`, see the
[Package Signing API Reference](../../../../reference/package-signing-api/).
In the `trusted_keys` table, the org ID of a tenant is
`cloacina::security::tenant_org_id("<tenant>")`.
