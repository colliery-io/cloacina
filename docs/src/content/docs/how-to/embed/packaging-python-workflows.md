---
title: "Packaging Python Workflows"
description: "How to package Python workflows as .cloacina archives for deployment to the daemon or server"
sidebar:
  order: 40
---

This guide shows how to make a `.cloacina` package from a Python workflow or a Python computation graph. You can deploy the package to the Cloacina daemon or to the server. You do not send your source environment.

A `.cloacina` package has a **`package.toml`** at the root and a Python module tree in a **`workflow/`** directory. The server and the daemon accept only this format. The older format, with `[tool.cloaca]` in `pyproject.toml` and a `manifest.json`, is obsolete. In a package, `pyproject.toml` only declares the dependencies (see Step 3).

## Prerequisites

- A Python workflow (see the [Python tutorials](../../../tutorials/embed/)), or a Python computation graph (see [Python API: Computation Graphs](../../../reference/python-api/computation-graphs/))
- `cloaca`, installed with `pip install cloaca`, and `cloacinactl`

`cloacinactl package new <name> --lang python` makes the files of a new package (see [Creating Your First Package](../../service/creating-your-first-package/)).

## Project Layout

```
data-pipeline/
├── package.toml             # package + metadata (REQUIRED, at the root)
└── workflow/                # REQUIRED directory: your modules live here
    └── data_pipeline/       # your entry module package
        ├── __init__.py
        └── tasks.py         # @cloaca.task decorators here
```

- The module tree **must** be in `workflow/`. If the module is at the top level (for example `data-pipeline/data_pipeline/`), the load fails with `Missing workflow source directory`.
- `entry_module` in `package.toml` is the dotted path **relative to `workflow/`** (here, `data_pipeline.tasks`). Without it, the loader imports `<name>.tasks`, where `<name>` is the package name with each `-` changed to `_`.

:::caution[Bare decorators, not WorkflowBuilder]
Tasks and triggers must register at **import time**, at module level, with **bare `@cloaca.task` and `@cloaca.trigger` decorators**. Before the loader imports your module, it makes the workflow context from `workflow_name`. The loader does not find tasks in a function or in an `if __name__ == "__main__"` block. `WorkflowBuilder` is only for the test in the process (Step 4).

Do **not** use `cloaca.WorkflowBuilder` in the module: a package has one workflow, and a `WorkflowBuilder` makes another one. The compiler of a server refuses the package. A daemon has no compiler: it loads the package and writes a warning to its log. Put a second workflow into a package of its own.
:::

## Step 1: Write `package.toml`

```toml
[package]
name = "data-pipeline"
version = "1.0.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "python"
workflow_name = "data_pipeline"
entry_module = "data_pipeline.tasks"
description = "ETL pipeline for analytics"
author = "you@example.com"
requires_python = ">=3.10"
```

`cloacinactl package new` writes a shorter file: `name`, `version`, `workflow_name` and `description`. The other keys of `[package]`, `language` and `entry_module` have defaults, and `package pack` writes each of them into the `package.toml` of the archive.

The `[metadata]` table has a **closed schema**. The parser rejects unknown keys. These are the keys:

| Field | Required | Description |
|-------|----------|-------------|
| `language` | no | `"python"` (or `"rust"`). Without it, a package with a `workflow/` folder is a Python package. |
| `workflow_name` | for workflows | The name of the workflow. |
| `graph_name` | for computation graphs | The name of the graph (in place of `workflow_name`). |
| `entry_module` | no | The dotted module path **relative to `workflow/`** that the loader imports. The default is `<name>.tasks`, with each `-` of the package name changed to `_`. A package whose module has a different name, for example a computation graph in `graph.py`, must set it. |
| `description` | no | A description for people. |
| `author` | no | The author or owner. |
| `requires_python` | no | A version specifier, for example `">=3.11"`. Cloacina checks it against the Python that runs the package: at `package validate`, at upload and at load. |
| `vendored` | written by `package build` | The `[metadata.vendored]` table: the Python version and the platforms of `vendor/`. See Step 3. Do not write it yourself. |
| `reaction_mode` / `input_strategy` | computation graphs | `when_any`/`when_all`, `latest`/`sequential`. |
| `accumulators` | computation graphs | `[[metadata.accumulators]]` entries: the configuration of the accumulators. |
| `providers` | packages that use constructors | `[metadata.providers]`: the constructor providers that the package uses, as Cargo dependency specs. For a Python package, this is the list that the compiler resolves. |

> **Do not** add a `package_type` key or a `[[metadata.triggers]]` table. The parser rejects both. You declare triggers in code with `@cloaca.trigger`.

## Step 2: Write Your Workflow

In your entry module (`workflow/data_pipeline/tasks.py`), declare the tasks with bare decorators at module level:

```python
import cloaca

@cloaca.task(dependencies=[])
def extract(context):
    source = cloaca.var("DATA_SOURCE")   # reads CLOACINA_VAR_DATA_SOURCE
    context.set("raw_data", fetch_from(source))
    return context

@cloaca.task(dependencies=["extract"])
def load(context):
    dest = cloaca.var("WAREHOUSE_URL")
    write_to(dest, context.get("raw_data"))
    return context
```

The `workflow_name` in `package.toml` puts the tasks into one workflow. Set `entry_module` to the file that defines the tasks. Or make `workflow/data_pipeline/__init__.py` import that file.

`cloaca.var()` and `cloaca.var_or("NAME", "default")` read `CLOACINA_VAR_<NAME>` on the host of the daemon or the server at runtime. See [Variable Registry](../variable-registry/).

## Step 3: Declare and Lock the Dependencies

A package runs with its own third-party libraries. The agent that runs the package installs nothing. It puts a folder with the dependencies of the package on `sys.path`. You can get that folder in two ways:

- **The compiler vendors (the default).** You publish the source, a `pyproject.toml` and a lock file. The compiler installs the wheels that the lock file names, for each platform in its settings. The server gives each agent the set for its platform.
- **You vendor (`--vendor`).** `cloacinactl package build --vendor` fills a `vendor/` folder on your machine, and the package contains it. The compiler downloads nothing for such a package.

### Declare the dependencies

Add a `pyproject.toml` at the package root. List the dependencies in `[project].dependencies`:

```toml
[project]
name = "data-pipeline"
version = "1.0.0"
dependencies = ["requests>=2.31", "pyarrow>=18"]
```

This list is the source of truth. If the package has no `pyproject.toml`, or no `[project].dependencies`, it has nothing to lock. The command tells you this.

### Build: write the lock file

```bash
cloacinactl package build .
```

The command needs [`uv`](https://docs.astral.sh/uv/) on `PATH`, or the path of `uv` in `CLOACINA_UV`. It resolves the dependencies to pinned versions with hashes (`uv pip compile --universal --generate-hashes`). It writes them to `requirements.lock` in the package root. It does not fill `vendor/`.

`cloacinactl package publish` runs `package build` first. Commit `pyproject.toml` and `requirements.lock`.

When you publish, the compiler installs the wheels for each of its platforms (by default `aarch64-linux` and `x86_64-linux`, for Python 3.11). It installs only built wheels whose hashes the lock file lists. It stores one set for each platform and does not change your package. A server or an agent that loads the package unpacks the set of its own platform into `vendor/<platform>/`. [Running the Compiler](../../service/running-the-compiler/#python-packages-vendoring-dependencies) gives the rules and the settings. `cloacinactl package inspect` shows a build error.

### Vendor on your machine: `--vendor`

```bash
cloacinactl package build . --vendor
```

With `--vendor`, the command also installs the wheels of each target platform into `vendor/<platform>/` (`uv pip install --target`, with `--only-binary :all:` and `--require-hashes`). It records the Python version and the platforms in `[metadata.vendored]` of `package.toml`:

```toml
# Written by `cloacinactl package build`: what is in vendor/. Do not edit.
[metadata.vendored]
python_version = "3.11"
platforms = ["aarch64-linux", "x86_64-linux"]
native = true
lock_file = "requirements.lock"
```

Cloacina uses a package with `vendor/` as it is. The compiler runs no `uv` for it and stores no set. Use `--vendor` in these cases:

- The package goes to a **daemon**. A daemon loads archives from a folder, and it has no compiler.
- The compiler cannot get the wheels: it has no index, and the wheels are not in its image.
- A dependency is not a pinned release from an index (for example, a URL or a local wheel).

You do not have to keep `vendor/` in version control. The build writes it again. A later build without `--vendor` keeps the `vendor/` folder of an earlier `--vendor` build, if `requirements.lock` is the same. If the lock file changes, the build stops. Then run the build with `--vendor` again. Or remove `vendor/` and the `[metadata.vendored]` table, and let the compiler vendor.

The default target of `--vendor` is the official agent image: Python 3.11 on Linux, for both CPU architectures. A platform name is `<arch>-<os>`, the same name that an agent reports. For a package with native dependencies that runs on a daemon on a Mac and on Linux agents, name each platform:

```bash
cloacinactl package build . --vendor \
  --platform aarch64-linux --platform x86_64-linux --platform aarch64-macos
```

The flags of `package build` (`--python-version`, `--arch`, `--platform`, `--locked`, `--no-lock`) and the cases that make the build fail are in the [CLI reference](../../../reference/cli/). If a dependency cannot be a pin with a hash, use `--vendor`. With `--vendor`, a dependency must have a built wheel for each target: the build compiles no source distribution.

### How Cloacina matches a package to an agent

- **Python version.** `requires_python` must allow the Python that runs the package. The vendored dependencies must be for the same `major.minor`. `package validate` and `package pack` check this against `--python-version`, or else the recorded version, or else 3.11. The server checks it at upload, and the loader checks it at load.
- **Platform, for a package with `vendor/`.** The loader uses `vendor/<its own platform>/`. If all the dependencies are pure Python (`native = false`), the package loads on all platforms. The loader refuses a package with compiled dependencies and no folder for the platform.
- **Platform, for a package that the compiler vendored.** The package loads only on the platforms that the compiler vendored for.

### Two packages, one library, different versions

One Python interpreter holds one version of a module. So in one process, the loader refuses a package that vendors a module at a different version from a package that loaded before it. The error names both packages, the module and both versions. The first package continues to run. This applies to inline tasks of an agent (`inline=True`), and to a server or a daemon that runs tasks itself. A worker process of an agent has its own interpreter, so it has no such conflict.

To move two packages to a new version of a shared library, publish both with the new version. Then restart the processes that load them. The check reads the `.dist-info` folders that the build writes. It does not find a conflict in a namespace package (such as `google`) or in a `vendor/` folder with no `.dist-info` folders. It also does not find a shared library that two modules each contain, or a new version of the same package.

### Imports and data files in a function

When a new version of the package comes into service, an open execution ends on the version that it started with. In a server that runs tasks itself, and for an inline task of an agent, both versions share one interpreter. An `import` statement for a module of your package gets the version of the task, at the top of a module and inside a function.

The modules of your package are all modules in `workflow/`, also one next to the package folder, such as `workflow/helpers.py`. If an installed library has the name of such a module, the package gets the library. `importlib.import_module` and `pickle` get the version in service.

An `import` statement in another package does not find your modules: it fails with `ModuleNotFoundError`. Put a module that two packages use into each of them, or into a library that each one vendors. `importlib.import_module` can still find the modules of another package in the same process. Do not use it for that: the result depends on the order in which the packages load.

A function can be the first to import a module of your package or a vendored library. It can also read a data file of the package. Find the file from the path of the module:

```python
from pathlib import Path

@cloaca.task(dependencies=[])
def load_rates(context):
    from data_pipeline import rates          # no other module imports it
    table = Path(__file__).with_name("rates.csv").read_text()
    context.set("rates", rates.parse(table))
    return context
```

The process that runs the task keeps the files of each version while its code can run. [The files of a Python package](../../../explanation/service/reconciler-pipeline/#the-files-of-a-python-package) tells you where they are and when the process removes them. Do not write to that folder.

### Size

The server refuses an upload over 100 MiB with status 413 (`CLOACINA_MAX_PACKAGE_BYTES`). An archive can unpack to at most 500 MiB (`CLOACINA_MAX_UNPACKED_BYTES`), 10,000 entries, and 10 times the archive size. Give each process that unpacks the archive the same value (see [Environment Variables](../../../reference/environment-variables/)).

With `--vendor`, each platform adds its own copy of the dependencies. For example, pyarrow, duckdb and pyiceberg for both architectures make a 157 MiB archive that unpacks to 549 MiB. When the compiler vendors, the limits apply to the set of each platform: one architecture of that example is 286 MiB unpacked, under the defaults.

### A `vendor/` folder that you fill yourself

A package with a `vendor/` folder and no `[metadata.vendored]` table loads. The loader puts `vendor/` itself on `sys.path`. The compiler and a build without `--vendor` do not change the folder. The loader refuses the package if it holds a wheel or a compiled file for a different platform.

:::caution[Stdlib Shadowing]
To prevent code injection, the loader **rejects** a package that vendors a module with one of these standard library names:

`os` `sys` `subprocess` `shutil` `socket` `http` `urllib` `ctypes` `importlib` `pathlib` `io` `json` `pickle` `marshal` `code` `codeop` `compile` `compileall` `builtins` `signal` `multiprocessing` `threading` `tempfile` `glob` `fnmatch`
:::

## Step 4: Test Before You Make the Package

To run a module with bare decorators in the process, give the workflow context that the loader gives. Put the **import** in a `WorkflowBuilder` with the same name as your `workflow_name`:

```python
import cloaca

with cloaca.WorkflowBuilder("data_pipeline"):   # stands in for the loader
    import data_pipeline.tasks

runner = cloaca.DefaultRunner("sqlite://:memory:")
try:
    result = runner.execute("data_pipeline", cloaca.Context())
    assert result.status == "Completed"
finally:
    runner.shutdown()
```

[Test a Python workflow](../testing-workflows/#test-a-python-workflow) shows how to test one task, a failure and a retry with `pytest`.

## Step 5: Build the Package

1. Optional: check the layout. `cloacinactl package validate .` does the same schema, `workflow/` and `entry_module` checks as the server, on a source directory or a packed archive. It does not upload.
2. If the package has dependencies (Step 3), run `cloacinactl package build .`. `pack` refuses dependencies that have no lock file and no `vendor/` folder.
3. Write the `.cloacina` archive:

   ```bash
   cloacinactl package pack . --out data-pipeline-1.0.0.cloacina
   ```

   Without `--out`, `pack` writes `<name>-<version>.cloacina` in the current directory. To sign the archive, add `--sign <KEY_FILE>`. If the layout is bad, `pack` fails immediately.

A `.cloacina` package is a tar archive with bzip2 compression. It contains `package.toml` and the `workflow/` tree, and `pyproject.toml`, `requirements.lock` and `vendor/` if they exist. All the files are in one `<name>-<version>/` top-level directory. See [Package Format](../../../explanation/engine/package-format/).

## Step 6: Deploy

**To the daemon:** copy the `.cloacina` file into a watched directory of the daemon, for example `~/.cloacina/packages/`. The reconciler of the daemon extracts the archive, imports your `entry_module` and registers the workflow. A daemon has no compiler, so a package with dependencies must contain them. Build it with `--vendor` and the platform of the daemon, for example `--platform aarch64-macos` for a Mac with Apple silicon.

**To the server:** upload the package with `cloacinactl package upload`, or with the HTTP API:

```bash
curl -X POST \
  -H "Authorization: Bearer $API_KEY" \
  -F "file=@data-pipeline-1.0.0.cloacina" \
  https://cloacina.example.com/v1/tenants/my_tenant/workflows
```

## Package a computation graph

A Python computation graph uses the same layout and steps. `workflow/market_maker/graph.py` holds the `@cloaca.reactor`, the accumulators, the `ComputationGraphBuilder` and the `@cloaca.node` functions (see the [Topology Dict Schema](../../../reference/python-api/computation-graphs/)). `cloacinactl package new <name> --lang python --kind graph` makes the files. In `package.toml`, set `graph_name` in place of `workflow_name`. This key tells the loader that the package is a graph:

```toml
[metadata]
language = "python"
graph_name = "market_maker"
entry_module = "market_maker.graph"
reaction_mode = "when_any"     # or "when_all"; default when_any
input_strategy = "latest"      # or "sequential"; default latest
```

Set `reaction_mode` to the `mode=` of your `@cloaca.reactor`. [Reaction criteria and input strategy](../../computation-graphs/sequential-strategy/) tells you how to choose. A Python package ships its source, so there is no compile step. After the upload, make sure that the graph loaded:

```bash
cloacinactl --tenant my_tenant graph list
cloacinactl --tenant my_tenant graph status market_maker
```

### One graph in each package

A package runs one computation graph: the one that `graph_name` names. These graphs do not run:

- each other graph of a graph package;
- each graph with a reactor in a package that has `workflow_name` and no `graph_name`.

Put each graph into a package of its own. A graph with no reactor can be in a workflow package: a task runs it with `@cloaca.task(invokes=...)`.

A package with such a graph builds and loads, and a warning names the graph. `cloacinactl package pack` and `package validate` print the warning on stderr. They read the source, so they see a graph whose name is a string. The build imports the package and sees each graph. After the build, `cloacinactl package versions` shows the warning below the row of the version.

## Troubleshooting

| Error | Fix |
|---|---|
| "Missing workflow source directory" | Move the module tree to `<pkg>/workflow/<module>/`. |
| "unknown field `package_type`" (or another `[metadata]` key) | Remove each key that is not in the table of Step 1. |
| `entry_module` does not resolve | Make the directory agree with the dotted path: `data_pipeline.tasks` needs `workflow/data_pipeline/tasks.py` and the `__init__.py` files. |
| "Python import for '...' timed out after 60s" | Code at module level must not block: move slow initialization into the task functions. To change the limit, set `CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS`. |
| "requires Python …, and this host runs Python …" | Change `requires_python`, or run the package on agents with a Python that it allows. |
| "has dependencies vendored for Python …" | Build again with `--python-version <MAJOR.MINOR>` of the Python that loads it. |
| "pins dependencies in requirements.lock and has no vendored dependencies for this platform" | Add the platform to the `--python-platform` setting of the compiler and publish again. For a daemon or a filesystem registry, build with `--vendor`. |
| "declares dependencies in pyproject.toml … and has no requirements.lock" | Run `cloacinactl package build .`, then publish again. The server returns status 400 with the code `python_dependencies_not_locked` for this error and for a refused line of `requirements.lock`. |
| "has native dependencies vendored for …, and none for this platform" | Build again and name each platform that runs it (`--arch both`, or `--platform`). |
| "vendors the module … at version …, and package …" | See [Two packages, one library, different versions](#two-packages-one-library-different-versions). |
| "package too large" | See [Size](#size). |
| "shadows Python stdlib module" | Remove or rename the vendored module. |
| "Empty package: importing '...' registered no tasks and no reactors" | Use bare decorators at module level (see [Project Layout](#project-layout)). |

## See Also

- [Running the Daemon](../running-the-daemon/)
- [Deploying the API Server](../../service/deploying-the-api-server/)
