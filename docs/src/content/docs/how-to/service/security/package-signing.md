---
title: "Sign and Verify Workflow Packages"
sidebar:
  order: 10
  label: "Package Signing"
---

Cloacina can sign workflow packages with Ed25519 keys. A signature lets you find changes to a package and verify who made it. This guide tells you how to do these tasks:

- Sign and publish a package with `cloacinactl`.
- Manage the keys that a tenant trusts on a server (`cloacinactl trusted-key`).
- Do the library tasks: turn on verification, generate and trust keys, sign, verify, and rotate keys.

For more information, see these pages:

- For the **trust model, and why signatures are optional**, see [Security Model](../../../../explanation/service/security-model/#signing-keys-and-the-trust-model).
- For the **full API** (the methods, the signature format, the error variants), see [Package Signing API Reference](../../../../reference/package-signing-api/).
- To **make the server refuse an upload with no signature**, see [Require signed packages](../../require-signed-packages/).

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
# my-package.cloacina and my-package.cloacina.sig
cloacinactl package upload my-package.cloacina
```

To send a signature file from a different path, use `upload --signature <SIG_FILE>`. The signature file is public. It holds the hash of the archive, the fingerprint of the key and the signature. Do not change the archive after you sign it. `upload` refuses a signature file that is for different bytes.

The server verifies the signature against the archive and against the trusted keys of the tenant. Then it uses the keys of the server-wide verification org, if the operator set one. For the answers to a refused upload, see [Require signed packages](../../require-signed-packages/#how-the-server-checks-an-upload). Each server verifies a signature that it gets, also a server that does not require signatures.

The Rust, Python and TypeScript clients can also send a signature:

- Rust: `upload_workflow_signed(package, signature, tenant)`
- Python: `upload_workflow(package, tenant, signature=...)`
- TypeScript: `uploadWorkflow(pkg, tenant, signature)`

The signature is the text of the `.sig` file.

## Upload a signed package in the web UI

The web UI does not sign. First sign with `cloacinactl package pack --sign`, so that the archive and its `.sig` file are in the same folder.

1. Open **Workflows**, then **Upload package**.
2. Select the `.cloacina` archive.
3. Select its signature file, `<archive>.sig`.
4. Select **Upload**.

The form sends the text of the signature file as the `signature` field of the upload. With no signature file, the form sends only the archive. A server that requires signatures refuses that upload. **Remove the signature file** clears the selection.

A refused upload shows `Upload refused:` with the code, what to do, and the message of the server:

| Code | What to do |
|---|---|
| `signature_required` | The server requires signed packages. Select the `.sig` file of the package. |
| `malformed_signature` | The file is not a detached signature. Select the `.sig` file that `pack --sign` wrote. |
| `package_tampered` | The signature is for different bytes. Select the `.sig` file of this archive, or sign it again. |
| `untrusted_signer` | The tenant does not trust the key. A tenant admin adds it with `cloacinactl trusted-key add`. |
| `signer_revoked` | A tenant admin revoked the key. Sign with a trusted key that is not revoked. |
| `invalid_signature` | The signature does not verify. Sign again with the key that the tenant trusts. |

## Manage a tenant's trusted keys on a server

A trusted key is an Ed25519 public key. An upload to a tenant passes the signature check when its signer is a live trusted key of that tenant. A live trusted key of the server-wide verification org also passes, if the operator set one. For the order of the lookup, see [Require signed packages](../../require-signed-packages/#how-the-server-checks-an-upload).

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
With `--require-signatures`, a revoke also stops the loaded packages that the key signed. A revoke is an outage of each package that has no other valid signature. Plan the revoke before you do it.
:::

On each pass of its reconciler (every 5 seconds by default), each replica reads the time of the last revoke of a trusted key. It reads this time for the org of the tenant and for the server-wide verification org. When the time changed, the replica checks each loaded package again. For a package whose only valid signature is from the revoked key, these changes occur:

- No replica starts a new execution of it. Each replica unloads it in approximately two passes (10 seconds by default), with no restart.
- The server cancels its executions that did not end. They end `Cancelled`, and the error names the fingerprint of the revoked key.
- Its schedules stop with the unload.
- The server refuses it permanently. The build status of that version becomes `failed`, and the build error names the fingerprint of the key (`cloacinactl package inspect`). The server does not load it again.

One `package.signer_revoked` row in the [audit record](../audit-record/) and one warning in the server log name the package, the version and the fingerprint. A package that also has a valid signature from a live trusted key continues to run. To bring back a refused package, publish a new version with a signature from a key that the tenant trusts.

A revoke of a key of the server-wide verification org has an effect on each tenant whose packages the key signed. A tenant can also trust the keys of a child org through a trust ACL (access control list). A revoke of such a key, or a revoke of the trust ACL, has the same effect. The server refuses each package whose only valid signatures are from these keys, as above. Without `--require-signatures`, a revoke changes no loaded package.

Over HTTP, the same operations are `POST`, `GET` and `DELETE` on `/v1/tenants/{tenant_id}/trusted-keys`. See the [HTTP API Reference](../../../../reference/http-api/#trusted-keys). Each add and each revoke writes a row to the [audit record](../audit-record/) (`trusted_key.add`, `trusted_key.revoke`).

In the `trusted_keys` table, the org ID of a tenant is `cloacina::security::tenant_org_id("<tenant>")`. A key that the library adds with that org ID is the same row as a key that the route adds.

## Turn on signature verification

To require verification, configure `SecurityConfig`:

```rust
use cloacina::security::SecurityConfig;

let config = SecurityConfig {
    require_signatures: true,
    // 32-byte master key. Only necessary to SIGN with keys in the
    // database. A load that only verifies does not need it.
    key_encryption_key: Some(master_key_bytes),
    // The server-wide verification org. `cloacina-server` checks an upload
    // against the trusted keys of its tenant first, then against the keys
    // of this org if one is set. With `None`, each tenant trusts only its
    // own keys.
    verification_org_id: Some(org_id),
};
```

When `require_signatures` is `true`, these packages fail to load: a package with no signature, and a package with a signature from an untrusted key or for changed bytes.

A runner with `require_signatures` verifies each package when it loads it. The package loads when all these conditions are true:

- The database has a signature row for its bytes, for the org of the tenant of the runner or for `verification_org_id`. The org of the tenant is `tenant_org_id(tenant)`, and `public` for an embedded runner. A row with no org does not count.
- The signer is a live trusted key of one of the two orgs.
- The signature verifies.

The runner reads the trusted keys from its database, or from the database that you give with `DefaultRunnerConfig::builder().signature_trust_database(...)`.

The `key_encryption_key` is a 32-byte key. The library uses it to encrypt the private signing keys in the database. Keep it in a secrets manager, and give it to the process at runtime.

## Generate and trust a signing key

Generate a signing key for your org. Then trust its public key, so that the packages that it signs verify:

```rust
use cloacina::security::{DbKeyManager, KeyManager};

let key_manager = DbKeyManager::new(dal);

// Generate a signing key (the private key is encrypted with master_key)
let key_info = key_manager
    .create_signing_key(org_id, "release-key-v1", &master_key)
    .await?;

// Export the public key to distribute it
let export = key_manager.export_public_key(org_id, key_info.id).await?;
println!("{}", export.public_key_pem);

// Trust the public key (from raw bytes or PEM)
key_manager
    .trust_public_key(org_id, &key_info.public_key, Some("Release Key"))
    .await?;
```

To let a parent org trust all the keys that a child org trusts, grant trust from the parent to the child:

```rust
key_manager.grant_trust(parent_org_id, child_org_id).await?;
```

## Sign a package

To sign with a key in the database, use `sign_package_with_db_key`. If the last argument is `true`, the signer stores the signature row for `org_id`:

```rust
use cloacina::security::{DbPackageSigner, PackageSigner};

let signer = DbPackageSigner::new(dal);

let signature = signer
    .sign_package_with_db_key(&package_path, org_id, key_id, &master_key, true)
    .await?;
```

To distribute a detached `.sig` file with the package:

```rust
use std::path::Path;
use cloacina::security::DetachedSignature;

let detached = DetachedSignature::from_signature_info(&signature);
detached.write_to_file(Path::new("my-package.cloacina.sig"))?;
```

To sign with a private key outside the database (the 32-byte Ed25519 seed), do as `cloacinactl package pack --sign` does:

```rust
use std::path::Path;
use cloacina::crypto::decode_private_key_pem;
use cloacina::security::DetachedSignature;

let private_key = decode_private_key_pem(&std::fs::read_to_string("release-key.pem")?)?;
let detached = DetachedSignature::sign(&std::fs::read(&package_path)?, &private_key)?;
detached.write_to_file(Path::new("my-package.cloacina.sig"))?;
```

## Verify a package

If the database is available, verify against a stored signature, or against a `.sig` file next to the package. The verification uses the trusted keys of the org:

```rust
use cloacina::security::{verify_package, SignatureSource};

let result = verify_package(
    &package_path,
    org_id,
    SignatureSource::Auto, // try the .sig file, then the database
    &package_signer,
    &key_manager,
)
.await?;
```

If you have only the public key and a detached signature (no database), verify offline:

```rust
use cloacina::security::verify_package_offline;

let result = verify_package_offline(&package_path, &signature_path, &public_key_bytes)?;
```

## Rotate signing keys

1. **Generate a new key:**
   ```rust
   let new_key = key_manager.create_signing_key(org_id, "release-v2", &master_key).await?;
   ```

2. **Trust the new key:**
   ```rust
   key_manager.trust_public_key(org_id, &new_key.public_key, Some("release-v2")).await?;
   ```

3. **Change CI to sign new packages with the new key.**

4. **During the change**, the old and the new signatures both verify, because the tenant trusts the two keys.

5. **After the change, revoke the old trusted key:**
   ```rust
   key_manager.revoke_trusted_key(org_id, old_trusted_key_id).await?;
   ```

6. **If you want, revoke the old signing key** to stop new signatures:
   ```rust
   key_manager.revoke_signing_key(org_id, old_signing_key_id).await?;
   ```

For the keys of a tenant on a server, steps 2 and 5 are `cloacinactl trusted-key add` and `cloacinactl trusted-key revoke`.

## See Also

- [Security Model](../../../../explanation/service/security-model/#package-signature-verification): the trust model and the threat model.
- [Package Signing API Reference](../../../../reference/package-signing-api/): the methods, the signature format, the audit events and the error variants.
- [Require signed packages](../../require-signed-packages/): make the server require signatures.
