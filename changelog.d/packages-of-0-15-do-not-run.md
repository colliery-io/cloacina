### Changed (breaking)

- **A package that 0.15 stored does not run on 0.16** (CLOACINA-T-1782). This
  is true for Rust and for Python. Publish each package again with a new
  version number.
  - `cloacinactl package list --needs-new-build` lists these packages with the
    cause. Before, the list had only packages with an old plugin interface.
  - A run request gives `404 workflow_not_loaded`. The text names the package,
    the version and the next step.
  - The server cancels each execution of such a version that has not ended,
    and records the cause. A task that a server sends out before that fails at
    once.
  - An activation of such a version gives `409 version_from_old_release`.
  - When the first load of a new version fails, the server does not go back to
    such a version.
  - The compiler does not build such a version again.
  - The server removes no package.

### Upgrade notes

- **Publish each package again after the upgrade to 0.16** (CLOACINA-T-1782).
  1. Before the upgrade, let the open executions end. The first start of a
     server of 0.16 cancels each execution that has not ended.
  2. After the upgrade, run
     `cloacinactl package list --needs-new-build --all-tenants` with a platform
     admin key.
  3. For each package on the list, set a new version number in `package.toml`
     and publish the package.
  4. Start each cancelled execution again.
