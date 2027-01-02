### Changed (breaking)

- **The signature of a package is in its archive** (CLOACINA-T-1780).
  `cloacinactl package pack --sign` writes the file `package.sig` into the
  archive. It wrote `<archive>.sig` next to it before.
  - The signature covers each file of the package. It does not change when
    you pack the same files again.
  - The server refuses an upload with a `signature` field
    (`400 signature_field_removed`): `PackageUploadForm.signature` is gone from
    the API. A `cloacinactl` before 0.16.0 sends it.
  - `cloacinactl package upload --signature` is gone. So are
    `upload_workflow_signed` and `upload_workflow_with` of the Rust client, and
    the `signature` argument of the Python and TypeScript clients. The upload
    page of the UI takes one file.
  - The codes `package_tampered`, `invalid_signature` and
    `signature_verification_error` are gone. A file that changed after the
    signature gives `403 untrusted_signer`.
  - In the `cloacina` crate, `DetachedSignature`, `PackageSigner`,
    `DbPackageSigner` and the functions `verify_package*` are gone.
    `security::AuthorTrust` checks the author of a package.
- **The version of a package must be a semantic version** (CLOACINA-T-1780),
  for example `1.0.0`. The server refuses another text, such as `1.0` or `v1`,
  with `400 version_not_semver`. `cloacinactl package validate` and `pack`
  refuse it before the upload.
- **The server refuses an archive with an entry that no signature can cover**
  (CLOACINA-T-1780): a link, a folder `target` or `.git`, an empty folder, a
  second `*.sig` file, or a file name that is not UTF-8 or has a backslash.
  `cloacinactl package pack` leaves these out, or names the file.
- **A package has one signature** (CLOACINA-T-1780). A revoke of its key stops
  the package. A second key that is live does not keep it in service.

### Changed

- **The same files signed with a new key replace a package whose key lost its
  trust** (CLOACINA-T-1780). After a revoke, sign the same version with a
  trusted key and upload it. The server builds the version again, with no new
  version number.
- **`cloacinactl package pack` does the checks of the upload**
  (CLOACINA-T-1780), and writes no archive for a package that the server
  refuses.
- **A database or storage fault during an upload gives `500 internal_error`**
  (CLOACINA-T-1780). It gave `400 upload_failed` before.

### Upgrade notes

- **Sign and upload packages with `cloacinactl` 0.16.0** (CLOACINA-T-1780). An
  earlier `cloacinactl` cannot upload a signed package to a server of 0.16.
- **A version number of 0.15.0 cannot be used again** (CLOACINA-T-1780). Raise
  the version of each package before you publish it to 0.16, also when its
  files are the same. The server refuses the old number with
  `400 version_from_old_release`.
- **A server without `--require-signatures` also refuses a package whose
  signature is from a key that it does not know** (CLOACINA-T-1780). Add the
  key with `cloacinactl trusted-key add`, or pack the package without `--sign`.
