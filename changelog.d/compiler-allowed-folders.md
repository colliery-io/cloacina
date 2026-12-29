### Security

- **A package cannot name a file on the disk of the compiler, if the operator
  did not allow the folder** (CLOACINA-T-1728). A package could name a
  `Cargo.toml` by its absolute path, in `Cargo.toml`, in
  `[metadata.providers]` or in `.cargo/config.toml`. The build error then showed
  text of that file. The compiler now refuses the package before cargo runs, in
  the fetch and in the build. The new setting `--allow-local-path`
  (`CLOACINA_COMPILER_ALLOW_LOCAL_PATH`) has the allowed folders. It is empty by
  default. A symbolic link does not lead out of an allowed folder. A `file:` URL
  is an absolute path too.

### Fixed

- **A Python package builds on a compiler with a low hard limit**
  (CLOACINA-T-1733). The describe step asked for more processes, open files or
  memory than the hard limit of the compiler allowed, and did not start. It now
  gets the hard limit, as the other steps of a build. The log names each limit
  that is lower, one time.

### Upgrade notes

- A package that uses a provider or a crate by an absolute path does not build
  after the upgrade, until you allow its folder (CLOACINA-T-1728). Set it before
  you start the new version: the compiler can build a Rust package in service
  again after an upgrade, and it tries that build one time.
  - `cloacina-compiler` and `cloacinactl compiler start`: `--allow-local-path
    <folder>`, or `CLOACINA_COMPILER_ALLOW_LOCAL_PATH`.
  - Builds that the server starts: `CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH`
    on the server. In the chart, it is `fleet.compiler.allowLocalPaths`.
  - The compiler of the chart: `compiler.allowLocalPaths`.

  A compiler with `--dev-workspace` allows that folder with no setting. A
  package with no absolute path needs nothing. A package that is loaded
  continues to run.
