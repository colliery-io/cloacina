### Changed (breaking)

- **A server with `--require-signatures` does not start without
  `CLOACINA_SECRET_KEK`** (CLOACINA-T-1781). The server needs it for the keys
  that sign the builds. The error says what to set.

### Changed

- **The compiler checks the author before a build** (CLOACINA-T-1781). It does so
  before it fetches a dependency or runs code of the package, and again when it
  stores the build. A package of a revoked author gets the build status `failed`
  with the reason. Before, the compiler built each package that was in the queue.
- **A build, its document and the active version change together**
  (CLOACINA-T-1781). The compiler signs the build and stores it in the package
  catalog. A failure between two steps leaves the version before it in service.

### Added

- **New compiler flags: `--require-signatures`, `--verification-org-id` and
  `--builder-key-file`** (CLOACINA-T-1781). Give the compiler the same
  signature settings as the server. `cloacinactl compiler start` takes them too,
  as flags or as keys of `[compiler]`. The Helm chart and the builds of the server
  do this for you.
- **`cloacina-server builder-key export` writes the builder key of a tenant to a
  file** (CLOACINA-T-1781), for a compiler that runs all the time. The compiler
  of the Helm chart uses it, so it keeps one key over restarts.
  `compiler.builderKey.existingSecret` gives it a key of your own.

### Upgrade notes

- **Set `CLOACINA_SECRET_KEK` before you upgrade a server that requires
  signatures** (CLOACINA-T-1781). Make a key with `openssl rand -base64 32`, keep
  a copy, and give each replica the same value. With the Helm chart, set it from
  a Secret in `server.extraEnv`. A server that has the variable needs no change.
- **If you run `cloacina-compiler` yourself and the server requires signatures,
  start the compiler with `--require-signatures` too** (CLOACINA-T-1781). Without
  it, the compiler builds a package that has no signature, and the server refuses
  the package at load.
