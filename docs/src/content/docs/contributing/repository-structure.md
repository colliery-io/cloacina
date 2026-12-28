---
title: "Repository Structure"
description: "Overview of the Cloacina repository organization, crate architecture, and the relationship between workspace members."
sidebar:
  order: 64
---

The Cloacina repository has twenty Rust crates. One of them builds the Python
wheel. This page tells what is where, and which crate to read for a given
subject. To list the examples, benchmarks and tests, read the folders; to
list the development tasks, run `angreal tree`.

## Directory layout

```
cloacina/
  crates/                          # Rust workspace members (20)
    cloacina/                      # Engine: tasks, workflows, runner, executor, registry, computation graph runtime
    cloacina-agent/                # Agent binary (cloacina-agent), with no database
    cloacina-api-types/            # Shared HTTP/WS wire types (list envelopes, health, delivery, reactor)
    cloacina-build/                # Build-script helper for binaries that link cloacina with PyO3 (rpath)
    cloacina-client/               # Published Rust client SDK (REST + WS follow)
    cloacina-compiler/             # Compiler binary (cloacina-compiler): cargo build of packages
    cloacina-computation-graph/    # Computation graph types for packaged cdylibs (SourceName, InputCache, GraphResult)
    cloacina-constructor-contract/ # Provider and constructor contract types (host + wasm32-wasip2)
    cloacina-fleet-protocol/       # Wire types of the protocol between the server and its agents
    cloacina-macros/               # Proc macros: #[task], #[workflow], #[trigger], #[reactor], #[computation_graph], accumulator and constructor macros
    cloacina-python/               # PyO3 crate of the `cloaca` Python module
    cloacina-server/               # Server binary (cloacina-server)
    cloacina-server-fleet/         # Agent fleet of the server: agents, pools, build Jobs (internal to the server)
    cloacina-service-dal/          # Data access of the server tables (internal to the server)
    cloacina-storage/              # Storage layer of the engine: connections, migrations, DAL, models, errors
    cloacina-tabular/              # Parquet and CSV writer of the database providers
    cloacina-testing/              # Test utilities: TestRunner, BoundaryEmitter
    cloacina-workflow/             # Small crate for workflow authors (Trigger trait, RetryPolicy, types)
    cloacina-workflow-plugin/      # FFI vtable for package cdylibs (CloacinaPlugin trait + package!() shell)
    cloacinactl/                   # CLI binary (cloacinactl)

  providers/                       # Constructor provider crates (own workspaces, not in the root workspace)
    cloacina-provider-fs/          # WASM task provider (read_file / write_file)
    cloacina-provider-kafka/       # Native stream accumulator provider (kafka_source)
    COMPAT.toml                    # Generated provider-to-core compatibility table
    PROVIDERS.md                   # Provider conventions and list

  clients/                         # Generated SDKs
    python/                        # Python client SDK (cloacina-client)
    typescript/                    # TypeScript client SDK (@cloacina/client)

  ui/                              # Leptos/WASM web UI (in the server image with the `embedded-ui` feature)
  charts/                          # Helm charts: cloacina-server (local Postgres subchart), cloacina-agent
  deploy/                          # Deploy files (docker-compose, compiler Dockerfile)
  docker/                          # Dockerfiles for the agent, compiler, demo and tests; demo compose stacks
  docs/                            # Starlight documentation site
  examples/                        # tutorials/, features/, performance/, fixtures/, constructor-contract/
  features/                        # Behaviour suite: Gherkin features, one folder per chapter
  review/                          # System review documents
  scripts/                         # Maintenance scripts (release gate, SDK checks, install.sh)
  tests/python/                    # Python pytest scenarios against a real `cloaca` import

  Cargo.toml                       # Workspace manifest (excludes examples/* and providers/*)
  CHANGELOG.md                     # Release notes
  changelog.d/                     # One file for each changelog entry that is not in a release yet
  Dockerfile                       # cloacina-server production image
  plissken.toml                    # API reference generation config
  rust-toolchain.toml              # Rust toolchain pin
  ruff.toml                        # Python lint rules
  .pre-commit-config.yaml          # Pre-commit hooks
  .angreal/                        # Task automation: one folder per command group, and harness/ (the shared library)
  .github/                         # CI workflows
```

The Python wheel manifest is `crates/cloacina-python/pyproject.toml`, not a
file at the repository root. Each crate has its integration tests in
`crates/<name>/tests/`.

## Crates

### Engine

- **`cloacina`**: the workflow orchestration library. It holds tasks,
  workflows, context, the runner, multi-tenancy, cron scheduling, the
  registry and reconciler, and the computation graph runtime
  (`src/computation_graph/`, `src/reactor/` and `src/accumulator/`). Its crate
  `cloacina-storage` stores data in PostgreSQL or SQLite through Diesel, and
  the database URL selects the backend.
  `cloacina` re-exports the types of `cloacina-computation-graph` and
  `cloacina-workflow-plugin`, so a user needs only one dependency. Its Cargo
  features are `postgres`, `sqlite` and `macros` (the defaults), `auth`,
  `constructor-packaging` and `constructors-wasm` (off by default, because
  it adds wasmtime). There is no `kafka` feature: event sources are provider
  crates.
- **`cloacina-storage`**: the storage layer of the engine. It has the database
  connections, the migrations, the data access layer (`DAL`), the database
  models and the error types. `cloacina` depends on it and re-exports the
  modules as `cloacina::dal`, `cloacina::database`, `cloacina::models`,
  `cloacina::error` and `cloacina::context`. Use them there: the crate has no
  API promise of its own. A method of the `DAL` that needs the package
  registry is an extension trait in `cloacina::registry` (`RegistryDal`,
  `PackageTaskSettings`).
- **`cloacina-workflow`**: the small crate for workflow authors: the
  `Trigger` trait, `TriggerResult`, `RetryPolicy` and the error types,
  without the full engine.
- **`cloacina-computation-graph`**: the types that a packaged computation
  graph cdylib needs at compile time (`SourceName`, `InputCache`,
  `GraphResult`). The `#[computation_graph]` macro expands into code that
  uses it.
- **`cloacina-macros`**: the procedural macros. See the
  [Macro Reference](../../reference/macros/).

### Packages

- **`cloacina-workflow-plugin`**: the FFI vtable of a package cdylib (the
  `CloacinaPlugin` trait) and the `package!()` shell. See the
  [FFI Vtable Reference](../../reference/ffi-vtable/).
- **`cloacina-build`**: a build-script helper (`cloacina_build::configure()`)
  for binaries that link cloacina with PyO3. It sets the `pyo3_build_config`
  cfgs and the libpython rpath, with macOS `.framework` support. It is not a
  package tool: a package needs no `build.rs`. See
  [`cloacina-build` and `build.rs`](../../reference/cloacina-build/).
- **`cloacina-compiler`**: the compiler binary. It claims pending package
  builds with an atomic query (`FOR UPDATE SKIP LOCKED` on PostgreSQL), runs
  `cargo fetch`, then `cargo build --release --lib --frozen --offline`, and
  saves the result as `compiled_data`.
- **`cloacina-constructor-contract`**: the serde-only provider and
  constructor contract types. It builds for the host and for
  `wasm32-wasip2`.

### Shared types and clients

- **`cloacina-api-types`**: the HTTP and WebSocket wire types of the server,
  the CLI and the SDKs.
- **`cloacina-fleet-protocol`**: the wire types of the protocol between the
  server and its agents: registration, heartbeat, work packet, cancel and
  result report.
- **`cloacina-client`**: the published Rust client SDK. See
  [Rust SDK](../../reference/sdks/rust/).

### Service

- **`cloacina-server`**: the multi-tenant server binary, on PostgreSQL. See
  the [HTTP API Reference](../../reference/http-api/).
- **`cloacina-server-fleet`**: the agent fleet of the server. It keeps
  the roster of agents and sends work to them. It sets the size of the agent
  pools, and it runs the build Jobs. It also has the package sources and the
  connections of the tenant schemas. `cloacina-server` uses the modules at its
  own paths. The crate has no API promise.
- **`cloacina-service-dal`**: the data access of the tables that only the
  server uses. It has API keys, local accounts, sign-in sessions, the agent
  fleet, pools and limits, tenant settings and declarations, and retention. The
  extension trait `ServiceDal` gives the `DAL` of `cloacina` a method for each
  one. The schema and the models stay in `cloacina-storage`.
- **`cloacina-agent`**: the agent binary, with no database connection.
- **`cloacinactl`**: the CLI binary. See the [CLI Reference](../../reference/cli/).

### Python and tests

- **`cloacina-python`**: the PyO3 crate of the `cloaca` module. It is a
  separate crate, so binaries that do not run Python do not link `pyo3`. To
  build the wheel for development, use
  `maturin develop --features "postgres,sqlite,macros,extension-module"`.
- **`cloacina-testing`**: `TestRunner` and the test fixtures. See the
  [cloacina-testing reference](../../reference/testing-crate/).

## Examples

`examples/tutorials/` holds the code of the tutorials, and
`examples/features/` one feature from start to end in each folder.
`angreal demos tutorials rust NN`, `angreal demos tutorials python NN` and
`angreal demos features <name>` run them. The harness and the CI matrix find
a new example folder without more configuration. If the folder has a
`package.toml`, the harness runs it as a package, not with `cargo run`.
`examples/performance/` holds the benchmarks (`angreal performance <name>`).

## Development

Use `angreal` for each build, test and demo: the tasks have the correct
flags, features and order. `angreal tree` lists them. Use
`angreal check crate <path>` for one crate: `all-crates` builds each example
and uses much disk. Each cargo command of the two check tasks stops after 30
minutes; `--timeout <minutes>` changes the limit. The summary counts the
timeouts apart from the failures. In CI scripts, use the angreal tasks.

## Development problems

**A debugger shows no local variables.** A debug build has line tables only:
a backtrace shows the function, the file and the line. For one build with
full debug information, set the variable `CARGO_PROFILE_DEV_DEBUG=full`
before the cargo command. That build compiles the crates of this repository
again.

**Pre-commit hooks refuse a commit.** The hooks of `.pre-commit-config.yaml`
include `fmt`, `cargo-check`, `insert-license` (the Apache 2.0 header of
`LICENSE-HEADER.txt` on each `.rs` file), `cargo-machete`, `ruff`,
`yamllint`, `codespell` and whitespace checks. Run `cargo fmt --all`. The
`insert-license` hook adds a missing header: stage the file again. Run
`angreal lint all` before you commit; `angreal ci fast` runs the lint suite
and the unit tests, with no Docker.

**Examples do not compile after an API change.** Run the demos to find each
break (`angreal demos tutorials rust 01`), and read `CHANGELOG.md` for renamed
methods and moved types.

**Docker services do not start: port in use.** Another process, often a
local PostgreSQL or Kafka, uses the port (`ss -tlnp` on Linux, `lsof -i` on
macOS). The development stack (`.angreal/docker-compose.yaml`) publishes
PostgreSQL on host port 15432, to prevent this conflict. The harness and the
tests use `localhost:15432`.

## See also

- [Packages and the FFI Boundary](../../explanation/engine/packaging/): how the cdylib and the FFI vtable work together.
- [Compiler and Server Deployment Runbook](../../how-to/service/running-the-compiler/): run the server and the compiler.
