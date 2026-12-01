---
title: "Repository Structure"
description: "Overview of the Cloacina repository organization, crate architecture, and the relationship between workspace members."
sidebar:
  order: 10
---

The Cloacina repository has fifteen Rust crates. One of them builds the Python
wheel. This page tells what is where, and which crate to read for a given
subject.

## Directory layout

```
cloacina/
  crates/                          # Rust workspace members (15)
    cloacina/                      # Engine: tasks, workflows, runner, DAL, executor, registry, computation graph runtime
    cloacina-agent/                # Agent binary (cloacina-agent), with no database
    cloacina-api-types/            # Shared HTTP/WS wire types (list envelopes, health, delivery, reactor)
    cloacina-build/                # Build-script helper for binaries that link cloacina with PyO3 (rpath)
    cloacina-client/               # Published Rust client SDK (REST + WS follow)
    cloacina-compiler/             # Compiler binary (cloacina-compiler): cargo build of packages
    cloacina-computation-graph/    # Computation graph types for packaged cdylibs (SourceName, InputCache, GraphResult)
    cloacina-constructor-contract/ # Provider and constructor contract types (host + wasm32-wasip2)
    cloacina-macros/               # Proc macros: #[task], #[workflow], #[trigger], #[reactor], #[computation_graph], accumulator and constructor macros
    cloacina-python/               # PyO3 crate of the `cloaca` Python module
    cloacina-server/               # Server binary (cloacina-server)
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
  examples/                        # Examples that you can run (see below)
  features/                        # Behaviour suite: Gherkin features, one folder per chapter
  review/                          # System review documents
  scripts/                         # Maintenance scripts (release gate, SDK checks, install.sh, served at get.cloacina.dev)
  tests/                           # Integration tests
    python/                        # Python pytest scenarios

  Cargo.toml                       # Workspace manifest
  CHANGELOG.md                     # Release notes
  Dockerfile                       # cloacina-server production image
  plissken.toml                    # API reference generation config
  rust-toolchain.toml              # Rust toolchain pin
  .angreal/                        # Task automation (check, ci, demos, docs, helm, lint, performance, providers, release, services, test, ui)
  .github/                         # CI workflows
```

The Python wheel manifest is `crates/cloacina-python/pyproject.toml`, not a
file at the repository root.

## Crates

### Engine

#### `cloacina`

The workflow orchestration library. It has:

- **Tasks:** the `Task` trait, retry policies and task deferral
  (`TaskHandle::defer_until`).
- **Workflows:** DAG construction, validation and execution order.
- **Context:** typed data that moves between tasks.
- **Persistence:** PostgreSQL and SQLite backends through Diesel. The backend
  comes from the database URL at runtime.
- **Runner:** `DefaultRunner` for orchestration, and `DefaultRunnerBuilder`
  to configure it.
- **Multi-tenancy:** one PostgreSQL schema for each tenant, with
  `SET search_path`.
- **Cron scheduling:** cron schedules that fire at least one time, with
  recovery of missed fires.
- **Registry:** workflow registration from `inventory` entries, and the
  reconciler that loads packages.
- **Computation graph runtime:** reactors, accumulators and the computation
  graph scheduler (`src/computation_graph/`). It also re-exports the types of
  `cloacina-computation-graph` and `cloacina-workflow-plugin`, so a user
  needs only one dependency.

**Key modules:** `src/{task,workflow,context,dal,executor,runner,registry,computation_graph,cron_trigger_scheduler,database,trigger,security}/`

**Cargo features:** `postgres` (default), `sqlite` (default), `macros`
(default), `auth`, `constructor-packaging`, `constructors-wasm`. The
`constructors-wasm` feature is off by default, because it adds wasmtime.
There is no `kafka` feature: event sources are provider crates. The PyO3
`extension-module` feature is on `cloacina-python`, not on this crate.

#### `cloacina-workflow`

The small crate for workflow authors. It has the types and traits that an
author needs, without the full engine: the `Trigger` trait, `TriggerResult`,
`RetryPolicy` and the error types. Its `packaged` feature is for cdylib
packages.

#### `cloacina-computation-graph`

The types that a packaged computation graph cdylib needs at compile time:
`SourceName`, `InputCache`, `GraphResult` and the related types. The
`#[computation_graph]` macro expands into code that uses this crate. It is to
computation graphs what `cloacina-workflow` is to workflows. The runtime
(reactors, accumulators, scheduler) is in `cloacina`.

#### `cloacina-macros`

Procedural macros:

- `#[task]`: declare a task function. `invokes = computation_graph("name")`
  calls a graph from the task.
- `#[workflow]`: declare a workflow module, with `triggers = [...]`,
  `params(...)` and `secrets(...)`.
- `#[trigger]`: declare a custom poll trigger or a cron trigger for a
  workflow, with `on = "..."`.
- `#[reactor]`: declare a reactor.
- `#[computation_graph]`: declare a graph. With `trigger = reactor("name")`,
  a reactor fires the graph. With no trigger, a task calls it with
  `invokes = computation_graph(...)`.
- `#[passthrough_accumulator]`, `#[stream_accumulator]`,
  `#[polling_accumulator]`, `#[batch_accumulator]`, `#[state_accumulator]`:
  one macro for each accumulator kind.
- `#[constructor]` and `constructor_provider!`: write a provider crate.
  `constructor!` declares a constructor node in a workflow.

### Packages

#### `cloacina-workflow-plugin`

The FFI vtable crate. A compiled package is a cdylib with a fixed vtable of
eleven methods (indices 0 to 10, `CloacinaPlugin` interface version 8).
`fidius` calls these methods at runtime. The macro
`cloacina_workflow_plugin::package!()` writes the full implementation. The
host (`cloacina`) loads packages through this trait, and does not need the
symbol names of the user code. See the [FFI Vtable Reference](../ffi-vtable/).

#### `cloacina-build`

A small build-script helper (`cloacina_build::configure()`) for binaries that
link cloacina with PyO3. It sets the `pyo3_build_config` cfgs and the
libpython rpath link argument, with macOS `.framework` support. It is not a
package tool. A package needs no `build.rs`. If the `Cargo.toml` of a package
has no `[lib] crate-type` or no `packaged` feature, the compiler adds them.

#### `cloacina-compiler`

The compiler binary. It polls the database for package builds with
`build_status = 'pending'`. For each build, it runs `cargo fetch`, then
`cargo build --release --lib --frozen --offline` against the vendored
registry of the operator. It saves the result as `compiled_data`. Each
compiler claims a build with an atomic query, so two compilers do not build
one package (`FOR UPDATE SKIP LOCKED` on PostgreSQL). The compiler has its own `/health`,
`/v1/status` and `/metrics` endpoints.

#### `cloacina-constructor-contract`

The provider and constructor contract crate. It has serde-only types
(`ProviderManifest`, `ConstructorManifest`, `PrimitiveKind`,
`ProviderRuntime`, the object-safe member traits and the wire types). It
builds for the host and for `wasm32-wasip2`. Provider crates and the loader
use it.

### Shared types and clients

#### `cloacina-api-types`

The HTTP and WebSocket wire types of the server, the CLI and the SDKs. They
include list envelopes (`ListResponse`, `TenantListResponse`), health types
(`GraphStatus`, `ReactorStatus`, `AccumulatorStatus`), delivery protocol
frames, reactor command types, `InputSlot` and the error body.

#### `cloacina-client`

The published Rust client SDK. It has a REST client and the WebSocket follow
path of `cloacinactl execution events --follow`.

### Service

#### `cloacina-server`

The server binary. It uses PostgreSQL and is multi-tenant, with one schema
for each tenant. It serves the REST API of the
[HTTP API Reference](../http-api/) under `/v1/*`, and also `/health`,
`/ready`, `/metrics` and `/openapi.json`. The server image is
`ghcr.io/colliery-io/cloacina-server`.

#### `cloacina-agent`

The agent binary. The agent has no database connection. It registers with a
server over REST, opens the delivery WebSocket, gets compiled packages by
digest and reports the results. It runs each task in a worker process. A
work packet marked `inline` runs in the agent process.

#### `cloacinactl`

The CLI binary. Its commands are `cloacinactl <noun> <verb>`. The nouns are
`accumulator`, `audit`, `backfill`, `compiler`, `constructor`, `daemon`,
`execution`, `graph`, `instance`, `key`, `package`, `reactor`, `secret`,
`server`, `tenant`, `trigger`, `trusted-key` and `workflow`. The commands
with no noun are `status`, `config`, `admin` and `completions`. Profiles are
in `~/.cloacina/config.toml`. See [CLI Reference](../cli/).

### Python

#### `cloacina-python`

The PyO3 crate of the `cloaca` Python module. It is a separate crate, so
binaries that do not run Python do not link `pyo3`. The `cloaca` module
wraps the `cloacina` engine:

- Decorators: `@cloaca.task`, `@cloaca.trigger`, `@cloaca.reactor`,
  `@cloaca.node`, `@cloaca.passthrough_accumulator`,
  `@cloaca.stream_accumulator`, `@cloaca.polling_accumulator`,
  `@cloaca.batch_accumulator`, `@cloaca.state_accumulator`,
  `@cloaca.boundary_schema`.
- Context managers: `cloaca.WorkflowBuilder`, `cloaca.ComputationGraphBuilder`.
- Classes: `cloaca.DefaultRunner`, `cloaca.DatabaseAdmin`.
- `cloaca.var()` and `cloaca.var_or()` read the `CLOACINA_VAR_*`
  environment variables.

To build the wheel for development, use
`maturin develop --features "postgres,sqlite,macros,extension-module"`. To
build it for a release, use `maturin build --release ...`.

### Test utilities

#### `cloacina-testing`

Test fixtures: `TestRunner` tests a workflow with no database.
`BoundaryEmitter` sends test boundaries to a computation graph. Workflow
projects use the crate in `[dev-dependencies]`.

## Examples

### `examples/tutorials/`

The tutorials. Each track has the code of a tutorial under
`docs/src/content/docs/tutorials/`.

- **`workflows/library/`**: Rust embedded tutorials 01 to 06.
- **`computation-graphs/library/`**: Rust computation graph tutorials 10, 11
  and 13, and the example `12-full-pipeline`.
- **`python/{workflows,computation-graphs}/`**: Python tutorials 01 to 08 for
  workflows, and 10, 11 and 13 for computation graphs.

To run a tutorial, use `angreal demos tutorials rust NN` or
`angreal demos tutorials python NN`.

### `examples/features/`

Each example shows one feature from start to end. To run one, use
`angreal demos features <name>`. The harness and the CI matrix find a new
example directory without more configuration. If the directory has a
`package.toml`, the harness runs it as a package, not with `cargo run`.

**Workflow features (`examples/features/workflows/`):**

| Directory | Feature |
|---|---|
| `complex-dag/` | Complex DAG topologies |
| `conditional-retries/` | `retry_condition` matchers (transient, all, never, custom) |
| `cron-scheduling/` | Scheduled workflow execution |
| `deferred-tasks/` | `TaskHandle::defer_until` patterns |
| `event-triggers/` | Custom `Trigger` trait implementations |
| `multi-tenant/` | Tenant isolation |
| `packaged-triggers/` | Trigger declarations in packaged workflows |
| `packaged-workflows/` | `.cloacina` workflow packages |
| `parameterized-workflow/` | Declared workflow params (`params(...)`) |
| `per-tenant-credentials/` | Database credentials for each tenant |
| `python-conditional/` | Packaged Python trigger rules and skipped tasks |
| `python-cron/` | Packaged Python cron trigger |
| `python-multi-tenant/` | One Python workflow in two tenants |
| `python-packaged/` | Packaged Python workflow |
| `python-parameterized/` | Python workflow with params |
| `python-retries/` | Python retry policy |
| `python-secrets/` | Python workflow secrets |
| `python-triggers/` | Packaged Python poll trigger |
| `python-workflow/` | Python wheel demo (venv + `run_pipeline.py`) |
| `registry-execution/` | Dynamic load from the registry |
| `simple-packaged/` | Smallest packaged workflow |
| `validation-failures/` | Macro validation failures (negative fixture; not in demos or CI) |
| `workflow-secrets/` | Workflow secrets (Rust) |

**Computation graph features (`examples/features/computation-graphs/`):**

| Directory | Feature |
|---|---|
| `cg-feature-tour/` | Tour of computation graph features, with a Kafka stream |
| `filtered-reactor/` | CEL predicates on reactor-to-workflow subscriptions |
| `packaged-graph/` | `.cloacina` computation graph package |
| `python-batch-graph/` | Python batch accumulator |
| `python-packaged-graph/` | Packaged computation graph in Python |
| `python-polling-graph/` | Python polling accumulator |
| `python-stateful-graph/` | Python state accumulator (rolling window) |

The repository also has `examples/constructor-contract/` (constructor and
provider fixtures, and seed providers), `examples/fixtures/` (package
fixtures for the test harness and the behaviour suite) and
`examples/wasm-operator-spike/`.

### `examples/performance/`

Performance benchmarks. To run one, use `angreal performance <name>`. The
names are `simple`, `parallel`, `pipeline`, `computation-graph-bench`,
`quick` and `all`.

| Directory | Benchmark |
|---|---|
| `simple/` | One task, as a baseline |
| `parallel/` | Parallel tasks |
| `pipeline/` | Sequential tasks |
| `computation-graph/` | Computation graph fire latency and throughput |

## Tests

### `tests/python/`

Integration scenarios in `pytest`. Each scenario tests one documented
behaviour against a real `cloaca` import. The scenarios cover the basic API,
workflow execution, context, errors, multi-tenancy, computation graphs and
packages.

### Tests of each crate

Each crate has its integration tests in `crates/<name>/tests/`: DAL tests,
executor, scheduler and reconciler tests, and end-to-end package tests.

## Configuration files

| File | Purpose |
|------|---------|
| `Cargo.toml` | Workspace manifest (lists the 15 crates; excludes `examples/*` and `providers/*`) |
| `rust-toolchain.toml` | Rust toolchain pin |
| `crates/cloacina-python/pyproject.toml` | Python wheel manifest; maturin reads `[tool.maturin]` |
| `plissken.toml` | API reference generation config |
| `ruff.toml` | Python lint rules |
| `.pre-commit-config.yaml` | Pre-commit hooks |
| `Dockerfile` | `cloacina-server` runtime image |
| `scripts/install.sh` | Install script of `cloacinactl`, served at get.cloacina.dev |
| `charts/cloacina-server/Chart.yaml` | Helm chart manifest of the server |
| `charts/cloacina-agent/Chart.yaml` | Helm chart manifest of the agent |

## Development

Use `angreal` for each build, test and demo. The angreal tasks have the
correct flags, features and order. Common tasks:

```bash
angreal tree                       # List each task
angreal check crate <path>         # cargo check of one crate (all-crates builds each example and uses much disk)
angreal test unit                  # Unit tests
angreal test all                   # Unit + macros + integration
angreal test coverage              # Merged llvm-cov of the workspace
angreal lint all                   # fmt + clippy + credential logging check
angreal services up                # Start local Postgres (host port 15432), Kafka and dex (Docker)
angreal docs build                 # Build the Starlight docs site
angreal demos features <name>      # Run a feature example
angreal demos tutorials rust NN    # Run Rust tutorial NN
angreal demos tutorials python NN  # Run Python tutorial NN
angreal helm test                  # Helm install on kind, then a /health check
```

You can also run cargo directly, but the angreal task definitions then do
not apply. In CI scripts, use the angreal tasks.

## See also

- [CLI Reference](../cli/): the `cloacinactl` commands.
- [HTTP API Reference](../http-api/): the REST endpoints of `cloacina-server`.
- [Compiler and Server Deployment Runbook](../../how-to/service/compiler-deployment-runbook/): run the server and the compiler.
- [Packages and the FFI Boundary](../../explanation/engine/packaging/): how the cdylib and the FFI vtable work together.
