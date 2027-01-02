---
title: "Package Manifest Reference"
description: "The layout of a .cloacina archive and the package.toml manifest: the [package] and [metadata] tables, vendored dependencies, build limits, accumulator settings and the unpack limits"
sidebar:
  order: 45
  label: "Package Manifest"
---

A `.cloacina` package is a bzip2 tar archive of source. All files are under
one top-level folder, `<name>-<version>/`, with a `package.toml` manifest and
the source. [Package Format](../../explanation/engine/package-format/) tells
why, and how a package loads.

## Archive layout

### Rust package

```
analytics-workflow-1.0.0.cloacina   (bzip2 tar)
└── analytics-workflow-1.0.0/
    ├── package.toml
    ├── Cargo.toml
    └── src/
        └── lib.rs                   # #[task], cloacina_workflow_plugin::package!()
```

The archive holds no binary. After upload, the compiler builds the cdylib for
each target platform and stores the artifacts with the package. A package
needs no `build.rs`: see the [package! macro](../package-shell-macro/).

### Python package

```
data-load-1.0.0.cloacina        (bzip2 tar)
└── data-load-1.0.0/
    ├── package.toml
    ├── workflow/                    # REQUIRED: the module tree
    │   └── data_load/
    │       ├── __init__.py
    │       └── tasks.py             # @cloaca.task, @cloaca.trigger
    ├── pyproject.toml               # optional: declares the dependencies
    ├── requirements.lock            # optional: the pinned versions and hashes
    └── vendor/                      # optional: vendored dependencies
        ├── aarch64-linux/           # one folder per platform, <arch>-<os>
        └── x86_64-linux/
```

The module tree **must** be under `workflow/`. The loader refuses a top-level
module with `Missing workflow source directory`. It adds `workflow/` and one
vendor folder to `sys.path` before the import. See
[Packaging Python Workflows](../../how-to/embed/packaging-python-workflows/).

## Python dependencies

`cloacinactl package build` reads `[project].dependencies` of
`pyproject.toml` and writes `requirements.lock`: each dependency pinned to a
version, with hashes. A package then gets its dependencies in one of two
ways.

**The compiler vendors.** For a package with a `requirements.lock` and no
`vendor/` folder, the compiler installs the wheels that the lock names, for
each platform of its settings. It stores one set per platform next to the
package. A set is an archive in the package format: a `package.toml` whose
`[metadata]` is the `[metadata.vendored]` record of one platform, and
`vendor/<platform>/`. The uploaded archive does not change. A server or an
agent that loads the package gets the set of its own platform only, and
unpacks it into `vendor/<platform>/`.

The compiler refuses a package that has dependencies and no lock file, and a
lock file that holds more than pinned versions with hashes. The server
refuses such an upload with the same checks, before it stores anything (code
`python_dependencies_not_locked`), and so does `cloacinactl package validate`.

**The package ships `vendor/`.** `cloacinactl package build --vendor` also
writes `vendor/<platform>/` (the installed wheels for one platform) and
`[metadata.vendored]` in `package.toml`. The name of a platform is
`<arch>-<os>` (`x86_64-linux`, `aarch64-linux`, `aarch64-macos`,
`x86_64-macos`, `x86_64-windows`): the name that an agent reports for
itself. The compiler
uses such a package as it is.

The loader picks the vendor folder in this order:

1. `vendor/<platform of the loading process>/`, when it exists.
2. With a `[metadata.vendored]` table and no folder for the loading platform:
   the folder of another platform, when no folder holds compiled code. The
   loader refuses a package with compiled code.
3. With no `[metadata.vendored]` table: `vendor/` itself (a folder that you
   fill by hand). The loader refuses it when it holds a wheel or a compiled
   file for another platform.

## Unpack limits

An archive unpacks to at most `--max-unpacked-bytes` /
`CLOACINA_MAX_UNPACKED_BYTES` (500 MiB by default). It unpacks to at most
10,000 files and folders, and to at most 10 times its own size. The server, the compiler,
the agent, the daemon and `cloacinactl package validate` and `pack` each read
the setting. An upload is at most the `--max-package-bytes` of the server
(100 MiB by default).

## `package.toml`

The manifest has two tables: `[package]` (the identity) and `[metadata]`
(the descriptor). A minimal manifest is `name`, `version` and, for a
workflow, `workflow_name`. The resolver fills in the other values.

### `[package]`

```toml
[package]
name = "data-load"
version = "1.0.0"
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | yes | The package name |
| `version` | string | yes | The [semantic version](https://semver.org/), for example `1.0.0`. The server refuses another text, such as `1.0` or `v1` |
| `interface` | string | no | The plugin interface. The default is `"cloacina-workflow-plugin"` |
| `interface_version` | integer | no | The manifest interface version. The default is `1` |
| `extension` | string | no | The archive extension. The default is `"cloacina"` |

The server reads the version of a package from `[package].version` of
`package.toml`. It does not read the version in `Cargo.toml`. A Rust package
has a version in both files, and the two must agree. `cloacinactl package
validate`, `pack`, `build` and `publish` refuse a Rust package whose
versions differ. The error names both files and both versions.

The check skips a `Cargo.toml` with no version of its own
(`version.workspace = true`). To upload a new version, change it in both
files.

### `[metadata]`

`[metadata]` deserializes into `CloacinaMetadata`, a **closed schema**
(`deny_unknown_fields`): the upload and the load refuse an unknown key.

```toml
# Rust
[metadata]
workflow_name = "analytics_workflow"
description = "ETL workflow for analytics data"
author = "you@example.com"
```

```toml
# Python
[metadata]
language = "python"
workflow_name = "data_load"
entry_module = "data_load.tasks"
requires_python = ">=3.10"

# Written by `cloacinactl package build`: what is in vendor/. Do not edit.
[metadata.vendored]
python_version = "3.11"
platforms = ["aarch64-linux", "x86_64-linux"]
native = true
lock_file = "requirements.lock"
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `language` | string | no | `"rust"` or `"python"`. Without it, the resolver reads the layout: `Cargo.toml` and `src/lib.rs` give `"rust"`, a `workflow/` folder gives `"python"`. Both, or neither, is an error |
| `workflow_name` | string | for workflows | The workflow name. A Rust package can take it from `#[workflow(name = …)]` |
| `graph_name` | string | for computation graphs | The graph name, in place of `workflow_name`. For Python, it marks a computation graph package: the loader then loads the graph, its reactors and the [triggers](../python-api/trigger/) of the module, and no workflow. A `@cloaca.task` or a `cloaca.workflow(triggers=[...])` in the module fails the build. A package that subscribes to a reactor, or that only declares reactors, has a `workflow_name`. A package runs [one graph](../../how-to/embed/packaging-python-workflows/#one-graph-in-each-package) |
| `entry_module` | string | Python only | The dotted module path, relative to `workflow/`, that the loader imports. The default is `<name>.tasks`, with each `-` of the package name changed to `_` |
| `requires_python` | string | no | A PEP 440 specifier, for example `">=3.10"` (Python only). The check uses the Python that runs the package: at `package validate`, at upload (the Python of the server) and at load (the loading interpreter) |
| `vendored` | table | no | `[metadata.vendored]`, written by `cloacinactl package build` (Python only) |
| `providers` | table | no | `[metadata.providers]`: the constructor providers that the package uses, keyed by the Cargo package name of the provider. Each value is a version string or a Cargo dependency table (`version`, `path`, `git`, `tag`, `branch`, `rev`). A `path` must be absolute, and in a folder that the compiler [allows](../../how-to/service/running-the-compiler/#6-allow-a-local-folder). For a Python package, this is the list that the compiler resolves and bundles. A Rust package uses its `Cargo.toml` |
| `description` | string | no | A description for persons |
| `author` | string | no | The author or owner |
| `reaction_mode` | string | computation graphs | `"when_any"` or `"when_all"` |
| `input_strategy` | string | computation graphs | `"latest"` or `"sequential"`. The reconciler applies it when it loads the graph |
| `accumulators` | array | computation graphs | `[[metadata.accumulators]]`: see below |
| `source` | table | no | `[metadata] source`: where the package came from. `cloacinactl package pack` writes it in a git checkout: see below |
| `build` | table | no | `[metadata.build]`: the CPU, the memory and the timeout of the build of the package, Rust or Python. See below |

### `[metadata] source`

Where the package came from: the repository, the commit, the package folder
and whether the working tree had changes that are not in a commit.
`cloacinactl package pack` and `package publish` write it into the
`package.toml` of the archive when the package folder is in a git checkout,
for Rust and Python packages. The source is part of the archive, so the
content hash and the signature cover it. `--no-source` writes none. The
commands do not change a `source` that you write in `package.toml`.

```toml
[metadata]
workflow_name = "data_load"
source = { repository = "https://git.example.com/team/jobs.git", commit = "4f6c0a9e1b2d3c4e5f60718293a4b5c6d7e8f901", path = "packages/data-load", dirty = false }
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `repository` | string | no | The URL of the remote `origin`, else of the first remote. A `user:password@` or `token@` part of the URL is removed. A scp-like address (`git@host:org/repo.git`) is kept as it is |
| `commit` | string | no | `HEAD` when the package was packed |
| `path` | string | no | The package folder from the repository root, with `/`. `.` is the root. In a monorepo it names the package |
| `dirty` | bool | no | `true` when `git status --porcelain` shows a change in the working tree: a changed, staged or untracked file anywhere in the repository |

Each field is optional. A package with no source loads as before. The
versions list, the package detail and each execution show the source. A
tenant with the setting `refuse_dirty_packages` refuses at upload a package
with `dirty = true` (`400`, code `dirty_package`). The setting is off by
default; a tenant admin sets it with `cloacinactl tenant settings set`.

:::caution[Servers before 0.13]
`[metadata]` has a closed schema: a server before 0.13 refuses a package that
has `source`. Pack with `--no-source` for such a server.
:::

`[metadata.vendored]` (Python only):

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `python_version` | string | **yes** | The Python `major.minor` for which the dependencies were installed, for example `"3.11"`. The package loads only on that `major.minor` |
| `platforms` | array of strings | **yes** | The platforms that have a `vendor/<platform>/` folder |
| `native` | bool | no (default `false`) | `true` when a folder holds compiled code: the package then loads on the listed platforms only. `false`: each dependency is pure Python, and the package runs on each platform |
| `lock_file` | string | no | The lock file, relative to the package root |

:::caution[Refused keys]
The closed schema refuses `package_type` and `[[metadata.triggers]]`, and an
old `[package] type = "computation_graph"` field or `[graph]` table. The FFI
metadata (Rust) or `graph_name` (Python) tells if a package is a workflow or
a computation graph. Declare the accumulator sources in the `#[reactor]`
macro.
:::

### `[metadata.build]`

The resources and the timeout of the build of the package. The build Job on
Kubernetes uses them. A Rust package and a Python package can declare them.

```toml
[metadata.build]
cpu_request = "2"
cpu_limit = "4"
memory_request = "8Gi"
memory_limit = "12Gi"
timeout_s = 1800
```

| Field | Type | Description |
|-------|------|-------------|
| `cpu_request` | string | The CPU request of the build container, a Kubernetes quantity (`2`, `1500m`) |
| `cpu_limit` | string | The CPU limit of the build container. `CARGO_BUILD_JOBS` is this limit, rounded up |
| `memory_request` | string | The memory request of the build container, a Kubernetes quantity (`8Gi`) |
| `memory_limit` | string | The memory limit of the build container. The address space limit of each build process follows it |
| `timeout_s` | integer | The build timeout in seconds. The Job deadline is this value and 420 s |

Each field is optional. The section has a closed schema: an unknown key is
an error.

**Defaults.** A value that the package does not declare is the default of
the operator. A package with no `[metadata.build]` builds with the defaults.
A package from before this section builds as before.

| Field | Default setting | Chart value | Default |
|---|---|---|---|
| `cpu_request` | `CLOACINA_TENANT_COMPILER_CPU_REQUEST` | `fleet.compiler.resources.requests.cpu` | `1` |
| `cpu_limit` | `CLOACINA_TENANT_COMPILER_CPU_LIMIT` | `fleet.compiler.resources.limits.cpu` | `2` |
| `memory_request` | `CLOACINA_TENANT_COMPILER_MEMORY_REQUEST` | `fleet.compiler.resources.requests.memory` | `4Gi` |
| `memory_limit` | `CLOACINA_TENANT_COMPILER_MEMORY_LIMIT` | `fleet.compiler.resources.limits.memory` | `6Gi` |
| `timeout_s` | `CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S` | `fleet.compiler.buildTimeoutSeconds` | `600` |

**Caps.** The operator sets one cap for each value, for all tenants:

| Field | Cap setting | Chart value |
|---|---|---|
| `cpu_request` | `CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST` | `fleet.compiler.buildCaps.cpuRequest` |
| `cpu_limit` | `CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT` | `fleet.compiler.buildCaps.cpuLimit` |
| `memory_request` | `CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST` | `fleet.compiler.buildCaps.memoryRequest` |
| `memory_limit` | `CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT` | `fleet.compiler.buildCaps.memoryLimit` |
| `timeout_s` | `CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S` | `fleet.compiler.buildCaps.timeoutSeconds` |

A cap that the operator does not set is the default. Thus with no caps, a
package can ask for less than the default, but not for more. The server
compares amounts, not text: `8000m` equals the cap `8`. A default above its
cap stops the server at start.

**Refusal at upload.** Each site that reads `package.toml` checks the
section: the upload, the compiler and `cloacinactl package validate`. It
refuses a value that is not a quantity, a `timeout_s` of `0`, and a request
above its limit:

```text
$ cloacinactl package validate ./demo-pkg
Error: invalid package.toml: [metadata.build] memory_limit: '12GB' is not a valid quantity: the suffix is not one Kubernetes knows
```

`cloacinactl` does not know the caps of the server. When the server runs
tenant builds (`CLOACINA_TENANT_COMPILERS=true`), the upload also checks the
caps. A value over its cap gets `400 build_limits_refused`, and the server
stores nothing. The message names the value and the cap:

```text
[metadata.build] memory_limit = '32Gi' is over the server's cap of '16Gi'
```

A request that is above the limit of the build gets the same code. One of
the two can be the default. For example, `memory_request = "8Gi"` alone is
above the default limit `6Gi`. Declare both.

**Refusal at build.** The operator can lower a cap after an upload. The next
build of a package over the new cap then fails, and the server clamps no
value. `build_error` starts with `the build was refused:`, and the
reason names the cap. Raise the cap, or upload a new version that asks for
less.

**`CARGO_BUILD_JOBS`.** The build gets `CARGO_BUILD_JOBS` set to its CPU
limit, rounded up: `cpu_limit = "1500m"` gives `2`.

**The address space limit.** Each process of a build runs under an address
space limit, `CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM`
(`fleet.compiler.buildRlimitMem`, default `8G`). When the package declares
`memory_limit`, the build gets the same ratio of the two. The limit is
`memory_limit` × `BUILD_RLIMIT_MEM` / the default memory limit, rounded up to
a whole MiB. With the defaults `8G` and `6Gi`, a package with
`memory_limit = "12Gi"` gets `16384M`. A package that does not declare
`memory_limit` gets `BUILD_RLIMIT_MEM` as it is.

**A maintenance build.** The server starts a maintenance build of a tenant
for the describe pass and the interface pass. It can rebuild packages from
their kept source, one after the other. Thus its Job gets the largest of each
value: the defaults, and the values of each package that it may rebuild. A
package over a cap adds nothing.

**The Docker actuator** builds each package with the defaults.

### `[[metadata.accumulators]]`

The manifest can change the type and the settings of each accumulator that
the code declares, by name. The reconciler merges these entries with the
declarations of the package. The same compiled graph can then use a
passthrough accumulator in development (events pushed by hand) and a stream
accumulator in production.

| Field | Required | Description |
|-------|----------|-------------|
| `name` | yes | The accumulator name in the graph code |
| `accumulator_type` | no | `"passthrough"` (the default), `"stream"` (a source from a provider), `"batch"`, `"polling"` or `"state"` |
| `config` | no | A table of string settings for the type, for example `provider`, `constructor`, `broker`, `topic` and `group` of a stream |

```toml
[[metadata.accumulators]]
name = "orderbook"
accumulator_type = "stream"

[metadata.accumulators.config]
provider = "cloacina-provider-kafka"
constructor = "kafka_source"
broker = "{{ KAFKA_BROKER }}"
topic = "prod.market.orderbook"
group = "market-maker-prod"

[metadata.providers]
cloacina-provider-kafka = "0.1"
```

The broker address is not in the package: `{{ KAFKA_BROKER }}` reads
`CLOACINA_VAR_KAFKA_BROKER` at run time. See
[Consume a Constructor Provider](../../how-to/constructors/consume-a-provider/).

## What the manifest does not hold

- **Triggers.** The code declares them, with `#[trigger]` (Rust) or
  `@cloaca.trigger` (Python). See
  [Packaged Triggers](../../tutorials/embed/14-packaged-triggers/).
- **Declared params and task docs.** The compiler reads them from the code
  and stores them in the metadata document of the package
  (`workflow_packages.metadata_document`). `declared_params` holds the JSON
  Schema input slots from `#[workflow(params(...))]` or
  `@cloaca.workflow_params(...)`. The web UI shows a typed run form from
  them, and the execute API checks the context against them. See
  [Declared params](../macros/#declared-params).

  The `what` and `why` task
  docs come from the `#[task]` doc comments or the `@task` docstrings. Each
  `WorkflowTaskNode` of the API gives them as `doc_what` and `doc_why`.

  The compiler also reads, as markdown:
  - the workflow doc: the doc comment of the `#[workflow]` module (Rust), or
    the module docstring of the `entry_module` of a Python workflow package.
    `WorkflowDetail` gives it as `workflow_doc`.
  - the graph doc: the doc comment of the `#[computation_graph]` module
    (Rust), or the module docstring of the `entry_module` of a Python graph
    package. `GraphStatus` gives it as `graph_doc`.
  - the reactor and accumulator docs. In Rust, they are the doc comment of
    the `#[reactor]` struct or of the accumulator function. In Python, they
    are the docstring of the `@cloaca.reactor` class or of the accumulator
    function. They split
    into `what` and `why` as task docs do. `GraphStatus` gives them in
    `node_docs`.

  A package built before version 3 of the metadata document has none of
  these docs until the compiler describes it again.

  To write these docs, see
  [Write Package Docs for the Web UI](../../how-to/service/document-a-package/).
