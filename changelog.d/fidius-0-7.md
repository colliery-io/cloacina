### Changed (breaking)

- **The `plugin_interface` goes from version 9 to version 10**
  (CLOACINA-T-1734). Cloacina now uses fidius 0.7.1, and the fidius ABI goes
  from 600 to 700. No method of the interface changed. The result of
  `execute_task` got the keys that the task removed (CLOACINA-T-1723). An agent, a
  daemon and an embedded runner of this release load only libraries that a
  build of this release made. See the upgrade notes.

### Changed

- **A process compiles a WASM component one time** (CLOACINA-T-1734). Before,
  each load of a task node compiled it two times. fidius keeps the 32
  components that the process used last. To find the compiled component, each
  run computes the SHA-256 of the component. That adds about 2 ms to a run
  for a component of 1 MB.
- **An error of a WASM provider has the text that the provider wrote to
  stderr**, for example its panic message (CLOACINA-T-1734).

### Fixed

- **A build with a native provider of another release fails**
  (CLOACINA-T-1734). The compiler opens the library of each bundled native
  provider. Before, a Rust package with such a provider built, and its tasks
  failed on the agent. The error names the provider.
- **A Python package with an old native provider is on the list of packages
  that need a new build** (CLOACINA-T-1734). The server sends it only to agents
  that can load the provider. Before, the server sent it to each agent.
- **A rebuild of a package in service that fails keeps the providers of the
  package** (CLOACINA-T-1734). Before, the compiler had already replaced them.
- **A rebuild for a new plugin interface also renews the builds for other
  target architectures** (CLOACINA-T-1734). Before, the agents of those
  architectures got the old library.

### Security

- **An archive cannot hide the size of a file from the unpack limit**
  (CLOACINA-T-1734). A size in a PAX record was not counted, so an archive of
  less than 1 KiB could write more than the limit to the disk.
- **An archive cannot put a file beside its package folder**
  (CLOACINA-T-1734). fidius 0.7.1 refuses such an archive.

### Upgrade notes

- **Each Rust package and each native provider needs a new build**
  (CLOACINA-T-1734). Upgrade in the order of the compatibility promise: scale
  the compilers to zero, then upgrade the servers, the compilers and the
  agents.
  - The compiler of this release builds each Rust package again from its kept
    source, one time. A package whose pins resolve to the crates of this
    release needs no more work.
  - A package that pins `0.15`, or has an old `Cargo.lock`, needs a person.
    Change the pin to `0.16`, update `Cargo.lock` and publish the package.
  - `cloacinactl package list --needs-new-build --all-tenants` lists the
    packages that need a new publish, with the reason and the step.
  - A package on the list runs on the agents of 0.15. When the last agent of
    0.15 of its tenant and pool stops, its tasks fail at once with the reason.
    Its schedules continue to start executions, and these fail. So publish the
    packages before you stop the last agent of 0.15.
  - An execution that started on a version that is no longer in service needs
    an agent of 0.15. Let such executions end before you upgrade the last
    agent.
- **A package that bundles a native provider needs a release of the provider
  for 0.16** (CLOACINA-T-1734). The native providers are `athena`, `duckdb`,
  `glue`, `iceberg`, `kafka`, `mysql`, `postgres` and `s3`. The releases for
  0.15 do not load on an agent of 0.16, and a build with one of them fails.
  Publish the package again after the provider has its release. The WASM
  providers `fs`, `http`, `pagerduty` and `slack` need no new release.
- **Authors of a provider set each fidius crate to `=0.7.1`**
  (CLOACINA-T-1734), and `cloacina-macros` and `cloacina-constructor-contract`
  to `0.16`.
