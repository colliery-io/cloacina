---
title: "Package Signing API Reference"
description: "The cloacina::security key-management, signing, and verification API surface, the trusted keys of a tenant on a server, the detached-signature format, audit event types, and verification error variants."
sidebar:
  order: 21
---

The `cloacina::security` module signs packages with Ed25519, manages keys, and verifies signatures. The [generated API reference](../api/rust/cloacina/security/) gives its traits (`KeyManager`, `PackageSigner`), their database implementations, the free verification functions, the types, `SecurityConfig` and the error enums. The signing primitives are in [`cloacina::crypto`](../api/rust/cloacina/crypto/signing/). This page gives the facts that an operator needs. For the concepts (keys, trust, access control lists), refer to [Security Model](../../explanation/service/security-model/#signing-keys-and-the-trust-model). For the procedures, refer to [Package signing](../../how-to/service/security/package-signing/).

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

## Key and signature rows

`trusted_keys` holds one row for each key in an `org_id`
(`UNIQUE(org_id, key_fingerprint)`), revoked or not. Thus you cannot trust a
revoked key again in the same `org_id`. `KeyManager` implementations do not
cache results, thus a revocation has an immediate effect.

`package_signatures` holds one row for each package hash and key
(`UNIQUE(package_hash, key_fingerprint)`), with a nullable `org_id`. The
upload route stores each row with the `org_id` whose trusted keys accepted
its signer. On a server, the rows of each tenant are in the schema of that
tenant. The load check does not count a row with no `org_id`.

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

`SecurityConfig` holds the same settings for a server. `require_signatures`
is `false` by default. Each tenant trusts the keys of `verification_org_id`.
`key_encryption_key` is the master key that decrypts the signing keys in the
database; verification does not need it.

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
- `key.signing.created` / `key.signing.revoked`
- `key.signing.create_failed` / `key.signing.revoke_failed`
- `key.exported`
- `key.trusted.added` / `key.trusted.revoked`
- `key.trusted.add_failed` / `key.trusted.revoke_failed`
- `key.trust_acl.granted` / `key.trust_acl.revoked`
- `key.trust_acl.grant_failed` / `key.trust_acl.revoke_failed`
- `verification.success` / `verification.failure`

A `key.*_failed` event gives the reason in `failure_reason`. The value is one of these words: `not_found`, `already_exists`, `invalid_key`, `encryption_error` and `database_error`. The event holds the ids of the owner and of the key. It holds no key name and no error text.

## Upload error codes

The upload route of `cloacina-server` gives these codes: `package_tampered`, `untrusted_signer`, `signer_revoked` and `invalid_signature` (403), and `malformed_signature` (400). Each other verification error gives `signature_verification_error` (403). If the server requires signatures and an upload has no signature, the code is `signature_required` (403).

`untrusted_signer`: no `org_id` of the lookup knows the key of the signer.
`signer_revoked`: an `org_id` of the lookup holds the key as revoked, and no
`org_id` holds it as live. `malformed_signature`: the signature file is not
correct, or this build does not know its version or algorithm.

## See Also

- [Package signing](../../how-to/service/security/package-signing/): the procedures (turn on verification, sign, verify, rotate keys).
- [Security Model](../../explanation/service/security-model/#package-signature-verification): the trust model and the threat model.
- [Require signed packages](../../how-to/service/require-signed-packages/): enforcement on the server.
- [API Error Envelope](../api-error-envelope/#403-forbidden): the HTTP error codes for signature failures.
