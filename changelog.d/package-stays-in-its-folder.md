### Changed

- **`cloacinactl package pack` always archives the same files**
  (CLOACINA-T-1662). It leaves out `node_modules`, `__pycache__` and
  `.cloacina` files for each package. Before, a package with a complete
  `package.toml` outside a git checkout kept them.

### Security

- **A package cannot name a file outside its folder** (CLOACINA-T-1662). The
  compiler read a relative path that left the package folder, in `Cargo.toml`
  or in `[metadata.providers]` of `package.toml`. The build error then showed
  text of a `Cargo.toml` on the machine of the compiler to the tenant. The
  compiler now refuses the package before cargo runs. An absolute path stays
  allowed.

### Fixed

- **`cloacinactl package` finds more packages that cannot build on the
  server** (CLOACINA-T-1662). Each one failed after the upload before.
  - `validate`, `pack`, `build` and `publish` refuse a relative `path` in
    `[metadata.providers]`, and a `Cargo.toml` key with `workspace = true`
    whose workspace is above the package folder. The path check of
    `Cargo.toml` also reads the crates in the package folder, workspace
    members, `package.build` and `lib.path`.
  - `package build` runs the path check of `validate`.
  - `validate` and `pack` check the unpacked size of each package, not only
    of one with `vendor/`, and count the files that a symbolic link names.
  - A symbolic link that leaves the package folder gets a warning: the archive
    holds a copy of its files. A link to a folder above it is refused.
