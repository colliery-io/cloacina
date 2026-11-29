---
title: "Package Signing API Reference"
description: "The cloacina::security key-management, signing, and verification API surface, the trusted keys of a tenant on a server, the detached-signature format, audit event types, and verification error variants."
sidebar:
  order: 21
---

The `cloacina::security` module signs packages with Ed25519, manages keys, and verifies signatures. This page lists the API only. For the concepts (keys, trust, access control lists), refer to [Security Model](../../explanation/service/security-model/#signing-keys-and-the-trust-model). For the procedures, refer to [Package signing](../../how-to/service/security/package-signing/).

```rust
use cloacina::security::{DbKeyManager, KeyManager, DbPackageSigner, PackageSigner};
```

In this API, an `org_id` is the owner of keys and signatures. On a server, each tenant has its own `org_id`.

## Trusted keys of a tenant on a server

On `cloacina-server`, each tenant has its own trusted keys. They are the rows of `trusted_keys` whose `org_id` is `tenant_org_id("<tenant>")`.

| Operation | HTTP route | CLI |
|---|---|---|
| Add a key | `POST /v1/tenants/{tenant_id}/trusted-keys` | `cloacinactl trusted-key add --pem-file <PATH>` or `--public-key <HEX>`, `[--name <NAME>]` |
| List the keys, with the revoked keys marked | `GET /v1/tenants/{tenant_id}/trusted-keys` | `cloacinactl trusted-key list` |
| Revoke a key | `DELETE /v1/tenants/{tenant_id}/trusted-keys/{key_id}` | `cloacinactl trusted-key revoke <ID> [--force]` |

The three routes need the permission `trusted_keys.manage` in the tenant of the path. The `admin` role of that tenant has it. A platform admin key has it for each tenant. The [HTTP API Reference](../http-api/#trusted-keys) gives the request and response bodies.

**Lookup order at upload.** If an upload has a signature, the server always checks it. First, the server looks for the signer in the trusted keys of the tenant. Then it looks in the trusted keys of the verification org (`--verification-org-id`), if you set one. The first `org_id` that holds the key as a live key decides. Thus a key that the tenant revoked, but that is live in the verification org, passes.

If the server has `--require-signatures`, it refuses an upload with no signature.

| Function | Description |
|---|---|
| `tenant_org_id(tenant: &str) -> UniversalUuid` | The `org_id` of a tenant: the UUIDv5 of the tenant name under a fixed namespace. The same name gives the same ID in each process. The secrets of the tenant use the same ID. |

## KeyManager

`KeyManager` is the trait that manages signing keys, trusted keys, and trust grants. Its implementations (for example `DbKeyManager`) are `Send + Sync`. They do not cache results, thus a revocation has an immediate effect.

| Method | Signature | Description |
|---|---|---|
| `create_signing_key` | `(org_id, name: &str, master_key: &[u8]) -> SigningKeyInfo` | Make a new Ed25519 signing key pair. Store the private key, encrypted with `master_key`. `name` must be unique for the `org_id`. |
| `get_signing_key_info` | `(org_id, key_id) -> SigningKeyInfo` | The metadata of a signing key, without the private key. The key must belong to `org_id`. For a key of a different `org_id`, the result is `KeyError::NotFound`. |
| `get_signing_key` | `(org_id, key_id, master_key: &[u8]) -> (Vec<u8>, Vec<u8>)` | Decrypt the key and return the raw bytes `(public_key, private_key)` for signing. The key must belong to `org_id`. For a key of a different `org_id`, the result is `KeyError::NotFound`. |
| `export_public_key` | `(org_id, key_id) -> PublicKeyExport` | Export a public key (fingerprint, PEM, raw bytes) to give to others. The key must belong to `org_id`. For a key of a different `org_id`, the result is `KeyError::NotFound`. |
| `trust_public_key` | `(org_id, public_key: &[u8], name: Option<&str>) -> TrustedKeyInfo` | Trust a raw 32-byte Ed25519 public key for verification. |
| `trust_public_key_pem` | `(org_id, pem: &str, name: Option<&str>) -> TrustedKeyInfo` | Trust a public key in PEM form. |
| `revoke_signing_key` | `(org_id, key_id) -> ()` | Stop all future signatures with this key. The key must belong to `org_id`. For a key of a different `org_id`, the result is `KeyError::NotFound`. |
| `revoke_trusted_key` | `(org_id, key_id) -> ()` | Stop all future verifications with this trusted key. `org_id` must trust the key directly. For a key of a different `org_id`, the result is `KeyError::NotFound`. |
| `grant_trust` | `(parent_org, child_org) -> ()` | Let `parent_org` trust all the keys that `child_org` trusts. |
| `revoke_trust` | `(parent_org, child_org) -> ()` | Remove a trust grant. |
| `list_signing_keys` | `(org_id) -> Vec<SigningKeyInfo>` | All signing keys of `org_id`, with the revoked keys. |
| `list_trusted_keys` | `(org_id) -> Vec<TrustedKeyInfo>` | The live keys that a verification for `org_id` accepts: its own keys and the keys that it gets through a trust grant. |
| `find_trusted_key` | `(org_id, fingerprint: &str) -> Option<TrustedKeyInfo>` | The live key with this fingerprint that `org_id` trusts, directly or through a trust grant. |

All methods are `async` and return `Result<_, KeyError>`.

`DbKeyManager` has three more functions:

| Function | Signature | Description |
|---|---|---|
| `list_org_trusted_keys` | `(org_id) -> Vec<TrustedKeyInfo>` | The keys that `org_id` trusts directly, with the revoked keys, oldest first. No key from a trust grant. `async`. |
| `revoked_key_marker` | `(org_ids: &[UniversalUuid]) -> (usize, Option<UniversalTimestamp>)` | The number of revoked trusted keys of `org_ids`, and the latest `revoked_at`. A reconciler reads it on each pass to find a new revocation. `async`. |
| `decode_public_key_pem` | `(pem: &str) -> Result<Vec<u8>, KeyError>` | The raw 32 bytes of an Ed25519 public key in PEM form. |

`trusted_keys` holds one row for each key in an `org_id` (`UNIQUE(org_id, key_fingerprint)`), revoked or not. Thus you cannot trust a revoked key again in the same `org_id`.

## PackageSigner

`PackageSigner` is the trait that signs packages and manages signatures. `DbPackageSigner` is the implementation that uses the database.

| Method | Signature | Description |
|---|---|---|
| `sign_package_with_db_key` | `(package_path, org_id, key_id, master_key: &[u8], store_signature: bool) -> PackageSignatureInfo` | Sign a package with a key from the database. If `store_signature` is true, store the signature for `org_id`. The key must belong to `org_id`. For a key of a different `org_id`, the result is `PackageSignError::KeyNotFound`. `async`. |
| `sign_package_with_raw_key` | `(package_path, private_key: &[u8], public_key: &[u8]) -> PackageSignatureInfo` | Sign offline with raw key bytes. |
| `sign_package_data` | `(package_data: &[u8], private_key: &[u8], public_key: &[u8]) -> PackageSignatureInfo` | Sign package bytes in memory. |
| `store_signature` | `(&PackageSignatureInfo) -> UniversalUuid` | Store a signature with no `org_id`. A check that filters on the `org_id` (the load check of a runner) does not count such a row. `async`. |
| `find_signature` | `(package_hash: &str) -> Option<PackageSignatureInfo>` | Find a stored signature by its package hash. `async`. |
| `find_signatures` | `(package_hash: &str) -> Vec<PackageSignatureInfo>` | All stored signatures of a package hash. `async`. |
| `verify_package` | `(package_path, org_id) -> PackageSignatureInfo` | Verify a package against a stored signature, with the trusted keys of `org_id`. `async`. |
| `verify_package_with_detached_signature` | `(package_path, &DetachedSignature, public_key: &[u8]) -> ()` | Verify a package against a detached `.sig` file and a given public key. |

The signing and verification methods return `Result<_, PackageSignError>`.

`DbPackageSigner` also has two methods that are not on the trait:

| Method | Signature | Description |
|---|---|---|
| `store_signature_for_org` | `(org_id, &PackageSignatureInfo) -> UniversalUuid` | Store a signature with the `org_id` whose trusted keys accepted its signer. This replaces a row for the same package hash and key. The upload route of the server uses it, in the schema of the tenant. `async`. |
| `find_signatures_for_orgs` | `(package_hash: &str, org_ids: &[UniversalUuid]) -> Vec<(PackageSignatureInfo, UniversalUuid)>` | The signatures of a package hash that were stored for one of `org_ids`, each with its `org_id`. The result does not include a row with no `org_id`. `async`. |

`package_signatures` holds one row for each package hash and key (`UNIQUE(package_hash, key_fingerprint)`), with a nullable `org_id`. On a server, the rows of each tenant are in the schema of that tenant.

## Free functions

| Function | Description |
|---|---|
| `verify_package(package_path, org_id, SignatureSource, &package_signer, &key_manager)` | Online verification. `SignatureSource::Auto` tries the `<package>.sig` file first, then the database. The result holds the `signer_fingerprint`. `async`. |
| `verify_package_offline(package_path, signature_path, public_key: &[u8])` | Verify with only a detached signature file and a public key. It needs no database. |
| `verify_package_bytes(package_data, org_id, SignatureSource, &package_signer, &key_manager)` | Verify package bytes in memory against the trusted keys of one `org_id`. `async`. |
| `verify_package_bytes_for_orgs(package_data, org_ids: &[UniversalUuid], SignatureSource, &package_signer, &key_manager)` | Verify package bytes in memory. The function looks for the signer in each `org_id` of `org_ids`, in order. It returns the result and the `org_id` that trusted the key. An empty list trusts no key. With bytes there is no file path, thus `SignatureSource::Auto` reads only the database. `async`. |
| `verify_detached_signature_for_orgs(package_data, &DetachedSignature, org_ids: &[UniversalUuid], &key_manager)` | Verify a signature that came with the bytes (the `signature` field of an upload). It reads no signature store. It looks for the signer in each `org_id` of `org_ids`, in order. It returns the result and the `org_id` that trusted the key. `async`. |
| `verify_stored_signature_for_orgs(package_data, org_ids: &[UniversalUuid], &package_signer, &key_manager)` | The load check: verify the signature rows stored for one of `org_ids`. `package_signer` reads the rows, and `key_manager` reads the trusted keys. The two can use different databases. The package passes if one row passes. `async`. |
| `verify_stored_signature_hash_for_orgs(package_hash: &str, org_ids: &[UniversalUuid], &package_signer, &key_manager)` | The same check for a package with a known hash. The reconciler uses it to check a loaded package again after a key revocation. It does not read the bytes again. `async`. |

The `cloacina::crypto` module has these signing functions:

| Function | Description |
|---|---|
| `generate_signing_keypair() -> GeneratedKeypair` | A new Ed25519 key pair: the private key, the public key, and the fingerprint. |
| `compute_key_fingerprint(public_key: &[u8]) -> String` | The SHA-256 hex fingerprint of a public key. |
| `sign_package(package_hash: &[u8], private_key: &[u8]) -> Vec<u8>` | The 64-byte Ed25519 signature of a package hash. |
| `verify_signature(package_hash, signature, public_key) -> ()` | Verify an Ed25519 signature of a package hash. |
| `decode_private_key_pem(pem: &str) -> Vec<u8>` | The 32-byte seed of an unencrypted Ed25519 private key in PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`). `openssl genpkey -algorithm ed25519` writes this format. |
| `encode_private_key_pem(private_key: &[u8]) -> String` | The same PEM from a 32-byte seed. |
| `public_key_of(private_key: &[u8]) -> Vec<u8>` | The 32-byte public key of a 32-byte seed. |

The functions that can fail return `Result<_, SigningError>`.

## The load check of a runner

If a runner has `require_signatures(true)`, its reconciler verifies each package when it loads it. The reconciler calls `WorkflowRegistry::verify_package_signature`.

| `DefaultRunnerConfig` builder method | Meaning |
|---|---|
| `require_signatures(bool)` | Turn on the check. |
| `verification_org_id(Option<UniversalUuid>)` | The verification org. The runner asks it after the `org_id` of its tenant. |
| `signature_trust_database(Option<Database>)` | The database that holds the trusted keys, if it is not the database of the runner. `cloacina-server` gives the admin database to the runner of each tenant. |

The `org_id` values that count are `tenant_org_id(<the tenant of the runner>)`, then `verification_org_id` if you set it. A package loads if these three conditions are true:

1. A row of `package_signatures` for its bytes has one of these values as `org_id`.
2. The signer is a live trusted key of one of these `org_id` values.
3. The signature verifies.

If a package does not pass, the reconciler does not load it. The load error and the `package.load.failure` audit event hold one of these codes: `missing_signature`, `untrusted_signer`, `revoked_signer`, `invalid_signature`. A tampered package or a malformed signature also gives `invalid_signature`. If the check cannot run (a database or key store error), the load fails with an internal error.

## SecurityConfig

`SecurityConfig` holds the signature settings of a server:

| Field | Meaning |
|---|---|
| `require_signatures: bool` | Refuse a package without a valid signature. Default `false`. |
| `key_encryption_key: Option<[u8; 32]>` | The master key that decrypts the signing keys in the database. Verification does not need it. |
| `verification_org_id: Option<UniversalUuid>` | The verification org. A key in it is trusted for each tenant. |

`SecurityConfig::require_signatures()` turns on the check. `SecurityConfig::development()` gives the default. `with_encryption_key(key)` sets `key_encryption_key`.

## Types

- **`SigningKeyInfo`**: `id`, `org_id`, `key_name`, `fingerprint` (SHA-256 hex of
  the public key), `public_key` (32-byte Ed25519), `created_at`, `revoked_at`.
  `is_active()` returns `revoked_at.is_none()`.
- **`TrustedKeyInfo`**: `id`, `org_id`, `fingerprint`, `public_key`, optional
  `key_name`, `trusted_at`, `revoked_at`. `is_active()` is the same as above.
- **`PublicKeyExport`**: `fingerprint`, `public_key_pem` (Ed25519
  SubjectPublicKeyInfo PEM), `public_key_raw` (32 bytes).
- **`PackageSignatureInfo`**: `package_hash` (SHA-256 hex of the archive),
  `key_fingerprint`, `signature` (64 bytes), `signed_at`.
- **`VerificationResult`**: `package_hash`, `signer_fingerprint`, optional `signer_name`.
- **`SignatureSource`**: `Database`, `DetachedFile { path }`, or `Auto` (the default).
- **`DetachedSignature`**: the `.sig` file that you can serialize. It has
  `from_signature_info`, `write_to_file`, `read_from_file`, `from_json`,
  `to_json` and `signature_bytes`. `DetachedSignature::sign(package_data, private_key)`
  signs bytes in memory with a 32-byte seed and needs no database.
  `is_for(package_data)` tells if the signature is for these bytes.
  `to_signature_info()` gives the row to store.

## Detached signature file format

`DetachedSignature::write_to_file` writes a JSON file, `<package>.sig`
(for `demo.cloacina`: `demo.cloacina.sig`). `cloacinactl package pack --sign`
writes this file. Its text is the `signature` field of an upload:

```json
{
  "version": 1,
  "algorithm": "ed25519",
  "package_hash": "abc123...",
  "key_fingerprint": "def456...",
  "signature": "base64...",
  "signed_at": "2026-01-28T12:00:00Z"
}
```

## Audit event types

Security operations emit structured `tracing` events for a security information and event management (SIEM) system. The fields include `org_id`, `package_path`, `package_hash`, `signer_fingerprint`, and `signature_verified`. The event types are:

- `package.load.success` / `package.load.failure`
- `package.signed` / `package.sign.failure`
- `key.signing.created` / `key.signing.create_failed` / `key.signing.revoked`
- `key.exported`
- `key.trusted.added` / `key.trusted.revoked`
- `key.trust_acl.granted` / `key.trust_acl.revoked`
- `verification.success` / `verification.failure`

## Verification errors

The verification functions return these `VerificationError` variants:

| Error | Meaning |
|-------|---------|
| `TamperedPackage` | The package content does not agree with the hash in the signature. |
| `UntrustedSigner` | No `org_id` in the lookup knows the key of the signature. |
| `RevokedSigner` | An `org_id` in the lookup holds the key as revoked, and no `org_id` holds it as live. |
| `InvalidSignature` | The cryptographic verification failed. |
| `SignatureNotFound` | The package has no signature. |
| `MalformedSignature` | The signature file is not correct, or its version or algorithm is unknown to this build. |
| `FileReadError` | The package file cannot be read. |
| `HashError` | The package hash cannot be computed. |
| `DatabaseError` | A database call failed. |
| `KeyManagerError` | A key manager call failed. |

The upload route of `cloacina-server` gives these codes: `package_tampered`, `untrusted_signer`, `signer_revoked` and `invalid_signature` (403), and `malformed_signature` (400). Each other verification error gives `signature_verification_error` (403). If the server requires signatures and an upload has no signature, the code is `signature_required` (403).

Key management operations return `KeyError` (`NotFound`, `Revoked`, `DuplicateName`, `InvalidFormat`, `InvalidPem`, `Encryption`, `Decryption`, `TrustAlreadyExists`, `TrustNotFound`, `Database`). Signing operations return `PackageSignError` (`FileReadError`, `SigningFailed`, `KeyNotFound`, `KeyRevoked`, `Database`, `SignatureNotFound`, `VerificationFailed`, `InvalidSignatureFile`).

## See Also

- [Package signing](../../how-to/service/security/package-signing/): the procedures (turn on verification, sign, verify, rotate keys).
- [Security Model](../../explanation/service/security-model/#package-signature-verification): the trust model and the threat model.
- [Require signed packages](../../how-to/service/require-signed-packages/): enforcement on the server.
- [API Error Envelope](../api-error-envelope/#403-forbidden): the HTTP error codes for signature failures.
