/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! Package signatures on the machine of the publisher (CLOACINA-A-0018,
//! CLOACINA-T-1780): `package pack --sign` and `package publish --sign`.
//!
//! The key is a file on this machine: an unencrypted Ed25519 private key in
//! PKCS#8 PEM, as `openssl genpkey -algorithm ed25519` writes it. This module
//! signs the files of the package here, and the signature goes into the
//! archive. The private key does not leave this process, and no message holds
//! it.

use std::path::Path;

use crate::shared::error::CliError;

/// Read the private key of `--sign`: the 32-byte Ed25519 seed.
///
/// On Unix, the function refuses a key file that group or others can read,
/// as `ssh` does. The permissions of the file protect the key.
fn load_signing_key(path: &Path) -> Result<Vec<u8>, CliError> {
    let metadata = std::fs::metadata(path).map_err(|e| {
        CliError::UserError(format!(
            "cannot read the signing key {}: {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(CliError::UserError(format!(
                "the signing key {} can be read by group or others (mode {mode:o}). \
                 Run `chmod 600 {}` and sign again.",
                path.display(),
                path.display()
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;
    let pem = std::fs::read_to_string(path).map_err(|e| {
        CliError::UserError(format!(
            "cannot read the signing key {}: {e}",
            path.display()
        ))
    })?;
    cloacina::crypto::decode_private_key_pem(&pem).map_err(|e| {
        CliError::UserError(format!(
            "{} is not a signing key this command reads: {e}. It reads an unencrypted \
             Ed25519 private key in PKCS#8 PEM (`openssl genpkey -algorithm ed25519`).",
            path.display()
        ))
    })
}

/// Check that the key file of `--sign` works, before a long build.
pub(crate) fn check_signing_key(key_file: &Path) -> Result<(), CliError> {
    load_signing_key(key_file).map(|_| ())
}

/// Sign the package folder `dir` with the key file: Ed25519 over the digest of
/// its files. The signature is the file `package.sig` of the folder. `pack`
/// archives it with the other files, and the server checks it.
pub(crate) fn sign_folder(dir: &Path, key_file: &Path) -> Result<(), CliError> {
    let private_key = load_signing_key(key_file)?;
    let failed = |e: String| CliError::UserError(format!("signing failed: {e}"));
    let digest = fidius_core::package::package_digest(dir).map_err(|e| failed(e.to_string()))?;
    let signature =
        cloacina::crypto::sign_package(&digest, &private_key).map_err(|e| failed(e.to_string()))?;
    std::fs::write(dir.join("package.sig"), signature).map_err(|e| failed(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina::crypto::{GeneratedKeypair, encode_private_key_pem, generate_signing_keypair};
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Writes a new test key to a file that only the owner can read.
    fn key_file(dir: &Path) -> (PathBuf, GeneratedKeypair) {
        let keypair = generate_signing_keypair();
        let path = dir.join("signing-key.pem");
        std::fs::write(&path, encode_private_key_pem(&keypair.private_key).unwrap()).unwrap();
        set_mode(&path, 0o600);
        (path, keypair)
    }

    fn set_mode(path: &Path, mode: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = (path, mode);
    }

    /// `package pack --sign` gives an archive with `package.sig`, 64 bytes that
    /// verify with the public key of the key file. The server checks the same
    /// digest.
    #[tokio::test]
    async fn pack_sign_writes_the_signature_into_the_archive() {
        use super::super::new::{self, ScaffoldKind, ScaffoldLang};

        let tmp = TempDir::new().unwrap();
        let (key, keypair) = key_file(tmp.path());
        let source = tmp.path().join("demo");
        new::run(
            "demo",
            ScaffoldLang::Python,
            ScaffoldKind::Workflow,
            Some(&source),
        )
        .unwrap();
        let archive = tmp.path().join("demo.cloacina");
        super::super::pack::run(
            &source,
            Some(&archive),
            Some(&key),
            super::super::pack::RecordSource::Off,
        )
        .await
        .expect("pack --sign");

        let unpacked =
            cloacina_workflow_plugin::unpack_limit::unpack_package(&archive, tmp.path()).unwrap();
        let digest = fidius_core::package::package_digest(&unpacked).unwrap();
        let signature = std::fs::read(unpacked.join("package.sig")).unwrap();
        assert_eq!(signature.len(), 64);
        cloacina::crypto::verify_signature(&digest, &signature, &keypair.public_key)
            .expect("the signature verifies");
        assert!(
            !source.join("package.sig").exists(),
            "the source stays as it is"
        );
        super::super::validate::run(&archive, None)
            .await
            .expect("a signed archive is valid");
    }

    #[cfg(unix)]
    #[test]
    fn a_key_file_that_others_can_read_is_refused() {
        let tmp = TempDir::new().unwrap();
        let (key, _) = key_file(tmp.path());

        for mode in [0o644, 0o640, 0o604] {
            set_mode(&key, mode);
            let err = sign_folder(tmp.path(), &key).unwrap_err();
            let text = format!("{err:?}");
            assert!(text.contains("chmod 600"), "{mode:o}: {text}");
        }
        set_mode(&key, 0o400);
        sign_folder(tmp.path(), &key).expect("a key only the owner reads signs");
    }

    #[test]
    fn a_file_that_is_no_key_is_refused() {
        let tmp = TempDir::new().unwrap();
        // A missing file.
        let err = sign_folder(tmp.path(), &tmp.path().join("absent.pem")).unwrap_err();
        assert!(format!("{err:?}").contains("cannot read"), "{err:?}");

        // A file that is no private key.
        let not_a_key = tmp.path().join("other.pem");
        std::fs::write(&not_a_key, "t1062 not a key").unwrap();
        set_mode(&not_a_key, 0o600);
        let err = sign_folder(tmp.path(), &not_a_key).unwrap_err();
        let text = format!("{err:?}");
        assert!(text.contains("PKCS#8"), "{text}");
        assert!(!text.contains("t1062 not a key"), "{text}");
    }
}
