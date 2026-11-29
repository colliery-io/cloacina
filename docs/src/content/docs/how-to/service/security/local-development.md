---
title: "Security in Local Development"
sidebar:
  order: 20
  label: "Local Development"
---

By default, Cloacina does not require package signatures. So local development needs no keys. This guide tells you about security in development and in continuous integration (CI).

## Default configuration

The default security configuration does not require signatures:

```rust
use cloacina::security::SecurityConfig;

// Default: no signatures required
let config = SecurityConfig::default();
assert!(!config.require_signatures);

// The same configuration, with a different name:
let config = SecurityConfig::development();
```

With this configuration, you can build, pack and upload packages without a signature. Your tests need no keys.

## Development procedure

In daily development, you need no security steps. Start the server **without** `--require-signatures` (the default). Then use the usual commands:

```bash
cloacinactl package new my-workflow --lang rust
cloacinactl package validate my-workflow
cloacinactl package pack my-workflow
cloacinactl package upload my-workflow/my-workflow.cloacina
```

The server accepts an upload with no signature. Only a server with `--require-signatures` refuses it (see [Require signed packages](../../require-signed-packages/)). If a signature file is next to the archive, `package upload` sends it. The server verifies each signature that it gets.

To sign from the command line, use `cloacinactl package pack --sign <KEY_FILE>` or `package publish --sign <KEY_FILE>`. See [Package signing](../package-signing/#sign-and-publish-a-package-with-cloacinactl). The sections below use the **library** signing API from Rust code.

## Test signatures locally

To test the signing functions locally, use the library API from a small Rust program or a test.

### 1. Generate a local key pair

```rust
use cloacina::crypto::generate_signing_keypair;

let keypair = generate_signing_keypair();
println!("Public key: {} bytes", keypair.public_key.len());
println!("Fingerprint: {}", keypair.fingerprint);

// Save the raw 32-byte keys for later use
std::fs::write("dev-key.pub", &keypair.public_key)?;
std::fs::write("dev-key.priv", &keypair.private_key)?;
```

These files hold the raw keys. `cloacinactl --sign` reads a PKCS#8 PEM key file. To write a PEM file from a raw private key, use `cloacina::crypto::encode_private_key_pem`.

### 2. Sign your package

```rust
use std::path::Path;
use cloacina::security::{DbPackageSigner, DetachedSignature, PackageSigner};

let signer = DbPackageSigner::new(dal);
let signature = signer.sign_package_with_raw_key(
    Path::new("./my-workflow/my-workflow.cloacina"),
    &private_key,
    &public_key,
)?;

// Write the detached signature file
let detached = DetachedSignature::from_signature_info(&signature);
detached.write_to_file(Path::new("./my-workflow/my-workflow.cloacina.sig"))?;
```

### 3. Verify locally

```rust
use std::path::Path;
use cloacina::security::verify_package_offline;

let result = verify_package_offline(
    Path::new("./my-workflow/my-workflow.cloacina"),
    Path::new("./my-workflow/my-workflow.cloacina.sig"),
    &public_key,
)?;

println!("Verified! Hash: {}", result.package_hash);
```

## Test verification failures

This test makes sure that the verification refuses a changed package:

```rust
use cloacina::security::{
    DetachedSignature, PackageSigner, VerificationError, verify_package_offline,
};

#[test]
fn test_tampered_package_fails() -> Result<(), Box<dyn std::error::Error>> {
    // Sign a package
    let signature = signer.sign_package_with_raw_key(&package_path, &private_key, &public_key)?;
    DetachedSignature::from_signature_info(&signature).write_to_file(&sig_path)?;

    // Change one byte
    let mut content = std::fs::read(&package_path)?;
    content[0] ^= 0xFF;
    std::fs::write(&package_path, &content)?;

    // The verification fails
    let result = verify_package_offline(&package_path, &sig_path, &public_key);
    assert!(matches!(result, Err(VerificationError::TamperedPackage { .. })));
    Ok(())
}
```

## Continuous integration

1. **Development and test jobs**: start the server without `--require-signatures`, and do not set `CLOACINA_REQUIRE_SIGNATURES`. Upload packages without a signature.

2. **Staging and production**: do these steps.
   - Start the server with `--require-signatures`.
   - Add the signing key to the trusted keys of each tenant (`cloacinactl trusted-key add`).
   - Sign in your CI workflow with `cloacinactl package publish --sign`.

   Keep the private key as a CI secret. Write it to a file that only the user of the CI job can read:

   ```yaml
   # .github/workflows/release.yml (example)
   - name: Sign and publish
     env:
       SIGNING_PRIVATE_KEY: ${{ secrets.SIGNING_PRIVATE_KEY }}
     run: |
       umask 077
       printf '%s\n' "$SIGNING_PRIVATE_KEY" > "$RUNNER_TEMP/release-key.pem"
       cloacinactl package publish my-workflow --sign "$RUNNER_TEMP/release-key.pem"
       rm -f "$RUNNER_TEMP/release-key.pem"
   ```

## Security checklist for production

Before you deploy to production, do these steps:

- [ ] Start the server with `--require-signatures`.
- [ ] Generate the signing keys, and keep them in a safe location.
- [ ] Add the trusted public keys of each tenant (`cloacinactl trusted-key add`).
- [ ] Decide if you need a server-wide verification org (`--verification-org-id`). The server trusts a key of the verification org for each tenant.
- [ ] Keep the 32-byte key-encryption master key in a secrets manager.
- [ ] Monitor the audit events `package.load.*`, `verification.*` and `key.*`.
- [ ] Test the verification in a staging environment.
- [ ] Write the procedure to rotate the keys.

## Troubleshooting

The library returns these `VerificationError` values. The server returns the error codes in brackets.

### "Signature not found" (`signature_required`)

The package has no signature. Do one of these steps:

- Sign the package before you upload it.
- In development, start the server without `--require-signatures`.

### "Package signed by untrusted key" (`untrusted_signer`)

The tenant does not trust the signing key. Add the public key to the trusted keys of the tenant:

```bash
cloacinactl trusted-key add --tenant <tenant> --pem-file signer.pub.pem --name release
```

In library code, call `KeyManager::trust_public_key`.

### "Package signed by a revoked key" (`signer_revoked`)

A tenant revoked the signing key. Sign the package with a key that the tenant trusts.

### "Package has been tampered with" (`package_tampered`)

The package changed after you signed it.

- Sign the package again after each change.
- Make sure that you upload the correct file.

### "Invalid signature" (`invalid_signature`)

The cryptographic verification failed.

- Make sure that you use the correct public key.
- Make sure that the signature file has no damage.
