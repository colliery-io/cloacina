### Changed (breaking)

- **The `plugin_interface` goes from version 9 to version 10**
  (CLOACINA-T-1734). Cloacina now uses fidius 0.7.0, and the fidius ABI goes
  from 600 to 700. No method and no type of the interface changed. An agent, a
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
  (CLOACINA-T-1734). fidius 0.7.0 refuses such an archive.

### Upgrade notes

- **Upgrade only when each native provider that you use has a release for
  0.16** (CLOACINA-T-1734). The native providers are `athena`, `duckdb`,
  `glue`, `iceberg`, `kafka`, `mysql`, `postgres` and `s3`. An agent of 0.16
  does not load their releases for 0.15, and a build with one of them fails.
  The changelog of each provider names its release for 0.16. The WASM
  providers `fs`, `http`, `pagerduty` and `slack` need no new release.

  To find the packages that use a native provider, run this query on the
  database of the 0.15 service, in the schema of each tenant and in `public`:

  ```sql
  SELECT DISTINCT package_name, version, p.provider_name
  FROM package_providers p JOIN workflow_packages w USING (package_name, version)
  WHERE p.runtime = 'native' AND w.build_status = 'success' AND NOT w.superseded;
  ```

- **Each Rust package and each native provider needs a new build**
  (CLOACINA-T-1734). Do these steps, with the upgrade order of the
  compatibility promise:
  1. If the server starts your agents, set `fleet.agentImage`
     (`CLOACINA_AGENT_IMAGE`) to the image of 0.15. Without this step, the
     server replaces the agents in step 2.
  2. Scale the compilers to zero, upgrade the servers, then start the
     compilers of 0.16. The compiler builds each Rust package in service again
     from its kept source, one time. The tasks of a package with a new build
     wait for an agent of 0.16.
  3. Run `cloacinactl package list --needs-new-build --all-tenants`. It lists
     the packages that need a new publish, with the reason and the step. These
     are Rust packages that pin `0.15` or have an old `Cargo.lock`, and
     packages with a native provider of 0.15.
  4. For each listed Rust package, set the pin to `0.16`. For a package with a
     native provider, set the version of the provider to its release for 0.16.
     Update `Cargo.lock`, and publish the package again. A new release of a
     provider does not start a build: a person must publish the package, also
     when its version requirement includes the new release.
  5. Let the executions end that started on an earlier version of a package.
     They need an agent of 0.15.
  6. Upgrade the agents to 0.16.
- **What occurs when the agents of 0.15 stop before the packages are ready**
  (CLOACINA-T-1734). A task waits while the compiler can still build its
  package again. A task of a package on the list fails at once with the
  reason. Its schedules continue to start executions, and these fail.
- **Authors of a provider set each fidius crate to `=0.7.0`**
  (CLOACINA-T-1734), and `cloacina-macros` and `cloacina-constructor-contract`
  to `0.16`.
