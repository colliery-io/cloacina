---
title: "Packaging Python Workflows"
description: "How to package Python workflows as .cloacina archives for deployment to the daemon or server"
sidebar:
  order: 40
---

This guide shows how to make a `.cloacina` package from a Python workflow. You
can deploy the package to the Cloacina daemon or to the server. You do not
send your source environment.

> **One format.** A `.cloacina` package has a **`package.toml`** at the root
> and a Python module tree in a **`workflow/`** directory. The server and the
> daemon accept only this format. Older docs used `[tool.cloaca]` in
> `pyproject.toml` and a `manifest.json`. That format is obsolete. In a
> package, `pyproject.toml` has one job: it declares the dependencies of the
> package (see Step 3).

## Prerequisites

- A Python workflow (see the [Python tutorials](../../../tutorials/embed/))
- `cloaca`, installed with `pip install cloaca`
- Knowledge of the daemon or the server deployment model

## Project Layout

The package root contains a `package.toml` and a `workflow/` directory. The
`workflow/` directory holds your module tree:

```
data-pipeline/
├── package.toml             # package + metadata (REQUIRED, at the root)
└── workflow/                # REQUIRED directory — your modules live here
    └── data_pipeline/       # your entry module package
        ├── __init__.py
        └── tasks.py         # @cloaca.task decorators here
```

The requirements are:

- The module tree **must** be in `workflow/`. If the module is at the top
  level (for example `data-pipeline/data_pipeline/`), the load fails with
  `Missing workflow source directory`.
- `entry_module` in `package.toml` is the dotted path **relative to
  `workflow/`** (here, `data_pipeline.tasks`).
- Tasks and triggers must register at **import time**, at module level. Use
  **bare `@cloaca.task` and `@cloaca.trigger` decorators**. Do **not** put
  them in a `WorkflowBuilder` context. Before the loader imports your module,
  it makes the workflow context from `workflow_name`. A `WorkflowBuilder`
  hides that context, and then the package has no tasks.
  `WorkflowBuilder` is only for the test in the process (Step 4).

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

The `[metadata]` table has a **closed schema**. The parser rejects unknown
keys. These are the keys:

| Field | Required | Description |
|-------|----------|-------------|
| `language` | yes | `"python"` (or `"rust"`). |
| `workflow_name` | for workflows | The name of the workflow. |
| `graph_name` | for computation graphs | The name of the graph (in place of `workflow_name`). |
| `entry_module` | yes, for Python | The dotted module path **relative to `workflow/`** that the loader imports. |
| `description` | no | A description for people. |
| `author` | no | The author or owner. |
| `requires_python` | no | A version specifier, for example `">=3.11"`. Cloacina checks it against the Python that runs the package: at `package validate`, at upload and at load. |
| `vendored` | written by `package build` | The `[metadata.vendored]` table: the Python version and the platforms of `vendor/`. See Step 3. Do not write it yourself. |
| `reaction_mode` / `input_strategy` | computation graphs | `when_any`/`when_all`, `latest`/`sequential`. |
| `accumulators` | computation graphs | `[[metadata.accumulators]]` entries: the configuration of the accumulators. |
| `providers` | packages that use constructors | `[metadata.providers]`: the constructor providers that the package uses, as Cargo dependency specs. For a Python package, this is the list that the compiler resolves. |

> **Do not** add a `package_type` key or a `[[metadata.triggers]]` table. The
> parser rejects both. You declare triggers in code with `@cloaca.trigger`,
> not in the manifest.

## Step 2: Write Your Workflow

In your entry module (`workflow/data_pipeline/tasks.py`), declare the tasks
with **bare `@cloaca.task` decorators at module level**. Do not use a
`WorkflowBuilder`:

```python
import cloaca

@cloaca.task(dependencies=[])
def extract(context):
    # cloaca.var() reads from CLOACINA_VAR_ env vars at runtime
    # See "External Configuration" section below
    source = cloaca.var("DATA_SOURCE")
    context.set("raw_data", fetch_from(source))  # Replace with your data function
    return context

@cloaca.task(dependencies=["extract"])
def transform(context):
    raw = context.get("raw_data")
    context.set("clean_data", clean(raw))  # Replace with your transform logic
    return context

@cloaca.task(dependencies=["transform"])
def load(context):
    dest = cloaca.var("WAREHOUSE_URL")
    write_to(dest, context.get("clean_data"))  # Replace with your load logic
    return context
```

The `workflow_name` in `package.toml` puts the tasks into one workflow. The
loader makes that workflow context before it imports `entry_module`. Your bare
decorators register the tasks in that context. Set `entry_module` to the file
that defines the tasks (`data_pipeline.tasks`, as above). Or make
`workflow/data_pipeline/__init__.py` import that file.

:::caution[Bare decorators — not WorkflowBuilder]
In a **packaged** workflow, do **not** put the tasks in
`with cloaca.WorkflowBuilder(...)`. That context manager is for a workflow
that runs in the process, and it sets its own workflow context. In a package,
it hides the context of the loader. Then the loader finds no tasks under your
`workflow_name` and rejects the package with
*"Empty package: importing '...' registered no tasks and no reactors"*. Use
bare `@cloaca.task` decorators. Let `workflow_name` in `package.toml` name the
workflow.

All the decorators **must** run at import time (module level). If an
`if __name__ == "__main__"` block holds the registration, the loader does not
find the tasks.
:::

## Step 3: Declare and Lock the Dependencies

A package runs with its own third-party libraries. The agent that runs the
package installs nothing. It puts a folder with the dependencies of the
package on `sys.path`. You can get that folder in two ways:

- **The compiler vendors (the default).** You publish the source, a
  `pyproject.toml` and a lock file. The compiler installs the wheels that the
  lock file names, for each platform in its settings. The server gives each
  agent the set for its platform.
- **You vendor (`--vendor`).** `cloacinactl package build --vendor` fills a
  `vendor/` folder on your machine, and the package contains it. The compiler
  downloads nothing for such a package.

### Declare the dependencies

Add a `pyproject.toml` at the package root. List the dependencies in
`[project].dependencies`:

```toml
[project]
name = "data-pipeline"
version = "1.0.0"
dependencies = [
    "requests>=2.31",
    "pyarrow>=18",
]
```

This list is the source of truth. If the package has no `pyproject.toml`, or
no `[project].dependencies`, it has nothing to lock. The command tells you
this.

### Build: write the lock file

```bash
cloacinactl package build .
```

The command needs [`uv`](https://docs.astral.sh/uv/) on `PATH`, or the path of
`uv` in `CLOACINA_UV`. It resolves the dependencies to pinned versions with
hashes (`uv pip compile --universal --generate-hashes`). It writes them to
`requirements.lock` in the package root. It does not fill `vendor/`.

```
data-pipeline/
├── package.toml
├── pyproject.toml           # the dependencies
├── requirements.lock        # the pinned versions and hashes
└── workflow/
    └── data_pipeline/
        └── tasks.py
```

`cloacinactl package publish` runs `package build` first. Thus a publish
writes the lock file. Commit `pyproject.toml` and `requirements.lock`.

### What the compiler does with the lock file

When you publish the package, the compiler builds it. For a Python package
with a `requirements.lock` and no `vendor/` folder, the compiler does these
steps:

1. It checks the lock file. The file can contain pinned versions
   (`name==version`) with `--hash` lines, environment markers and comments.
   It must contain nothing else. The compiler refuses an option line (`-r`,
   `--index-url`, `--find-links`), a URL or a path, and gives the line number.
   The lock file must pin each dependency of `pyproject.toml`.
2. It installs the wheels with `uv`, one time for each platform in its
   settings. The default platforms are `aarch64-linux` and `x86_64-linux`, for
   Python 3.11. It uses `--only-binary :all:`, `--no-deps` and
   `--require-hashes`. Thus it installs only what the lock file names. It
   refuses a wheel if the lock file does not list its hash.
3. It stores one set of dependencies for each platform, next to the package.

The compiler does not change the package that you uploaded. A server or an
agent that loads the package gets the set for its own platform. It unpacks the
set into `vendor/<platform>/`.

The build fails in these cases. `cloacinactl package inspect` shows the error:

| Case | The error names |
|---|---|
| `pyproject.toml` declares dependencies, and the package has no `requirements.lock` and no `vendor/` | the package and the dependencies |
| The lock file holds an option, a URL, a path or a pin with no hash | the line |
| The lock file does not pin a dependency of `pyproject.toml` | the dependency |
| A dependency has no wheel for a platform (the compiler builds no source distribution) | the dependency, the platform and the Python version |
| A wheel is not in the wheel source of the compiler (an offline compiler with a wheel folder or a cache) | the dependency and the source |
| The lock file does not list the hash of a wheel | the dependency |
| `requires_python` excludes the Python version of the compiler | both versions |
| The compiler image has no `uv` | `uv` |
| The set of one platform is over the unpack limits (see Size) | the size and the limit |

`cloacinactl package validate` and `package pack` check the first three cases
before the upload.

The settings of the compiler control the source of the wheels (a package
index, or wheels in the compiler image). They also control the platforms and
the Python version that the compiler vendors for. See
[Running the Compiler](../../service/running-the-compiler/#python-packages-vendoring-dependencies).

### Vendor on your machine: `--vendor`

```bash
cloacinactl package build . --vendor
```

With `--vendor`, the command also does these steps:

1. It installs the wheels of each target platform into `vendor/<platform>/`
   (`uv pip install --target`, with `--only-binary :all:` and
   `--require-hashes`).
2. It records the Python version and the platforms in `[metadata.vendored]` of
   `package.toml`.

```
data-pipeline/
├── package.toml             # now with [metadata.vendored]
├── pyproject.toml
├── requirements.lock
├── workflow/
│   └── data_pipeline/
│       └── tasks.py
└── vendor/
    ├── aarch64-linux/       # wheels for 64-bit ARM Linux agents
    │   ├── requests/
    │   └── pyarrow/
    └── x86_64-linux/        # wheels for 64-bit x86 Linux agents
        ├── requests/
        └── pyarrow/
```

```toml
# Written by `cloacinactl package build`: what is in vendor/. Do not edit.
[metadata.vendored]
python_version = "3.11"
platforms = ["aarch64-linux", "x86_64-linux"]
native = true
lock_file = "requirements.lock"
```

Cloacina uses a package with `vendor/` as it is. The compiler runs no `uv` for
it and stores no set. Use `--vendor` in these cases:

- The package goes to a **daemon**. A daemon loads archives from a folder, and
  it has no compiler.
- The compiler cannot get the wheels: it has no index, and the wheels are not
  in its image.
- A dependency is not a pinned release from an index (for example, a URL or a
  local wheel).

You do not have to keep `vendor/` in version control. The build writes it
again.

A later build without `--vendor` keeps the `vendor/` folder of an earlier
`--vendor` build, if `requirements.lock` is the same. If the lock file
changes, the build stops. Then run the build with `--vendor` again. Or remove
`vendor/` and the `[metadata.vendored]` table, and let the compiler vendor.

### Flags

| Flag | Default | Meaning |
|------|---------|---------|
| `--vendor` | off | Also fill `vendor/<platform>/` and record it. |
| `--python-version <MAJOR.MINOR>` | `3.11` | The Python version for the lock (and with `--vendor`, for the vendored dependencies). |
| `--arch <x86_64\|aarch64\|both>` | `both` | With `--vendor`: the CPU architecture of the Linux agents. |
| `--platform <ARCH-OS>` | — | With `--vendor`: a platform to vendor for. You can give it more than one time. The values are `aarch64-linux`, `x86_64-linux`, `aarch64-macos`, `x86_64-macos` and `x86_64-windows`. It replaces the platforms of `--arch`. |
| `--locked` | off | Use the `requirements.lock` in the package as it is. Without it, the build resolves the versions again. |
| `--no-lock` | off | Read no `pyproject.toml`, write no lock file and do not change `vendor/`. |

The default target of `--vendor` is the official agent image: Python 3.11 on
Linux, for the two CPU architectures of the image. A package with native
dependencies can run on a daemon on a Mac and on Linux agents. For this, name
each platform:

```bash
cloacinactl package build . --vendor \
  --platform aarch64-linux --platform x86_64-linux --platform aarch64-macos
```

A platform name is `<arch>-<os>`. An agent reports its platform with the same
name.

### What the build refuses

- **`uv` is not installed.** The error tells you how to install it.
- **A `requires_python` that excludes the target Python.**
- **Without `--vendor`: a lock file that the compiler refuses** (see the table
  above). If a dependency cannot be a pin with a hash, use `--vendor`.
- **With `--vendor`: a dependency with no wheel for the target.** A package
  holds only built wheels. The build compiles no source distribution. The
  error names the dependency, the platform and the Python version. Pin a
  version that has a wheel, or remove the dependency.
- **With `--vendor`: a `vendor/` folder with files that the command did not
  write.** The command writes only `vendor/<platform>/` folders. Move the
  files that you copied out of `vendor/`, and declare them in
  `pyproject.toml`. Or build without `--vendor` to keep `vendor/` as it is.

### How Cloacina matches a package to an agent

- **Python version.** `requires_python` must allow the Python that runs the
  package. The vendored dependencies must be for the same `major.minor`.
  `cloacinactl package validate` and `package pack` check this against
  `--python-version`. If that flag is not set, they use the recorded version,
  or else 3.11. At upload, the server checks it against its own Python and
  refuses a package that does not agree. The loader checks it against the
  interpreter of the process that loads the package.
- **Platform, for a package with `vendor/`.** The loader uses
  `vendor/<its own platform>/`. If all the dependencies are pure Python
  (`native = false`), the package loads on all platforms, from one of its
  folders. The loader refuses a package with compiled dependencies and no
  folder for the platform. The error names the platforms of the package and
  the platform that the loader needs.
- **Platform, for a package that the compiler vendored.** The package loads
  only on the platforms that the compiler vendored for. A server or an agent
  gets only the set for its own platform. On another platform, the load fails
  with an error that names the platform. The compiler also checks the Python
  version: `requires_python` must allow the version that it vendors for. The
  loader refuses a set for a `major.minor` that is not the version of its
  interpreter.

### Two packages, one library, different versions

This section is about packages in one process. These are the tasks that an
agent runs inline (`inline=True`), and a server or a daemon that runs tasks
itself. A task in a worker process of an agent has its own interpreter and one
package. Thus two such packages on one agent can vendor different versions of
a library.

One process has one Python interpreter. Python imports a module one time, and
all the packages in the process get that copy. Thus, when a package loads, the
loader compares each top-level module of its vendor folder with the packages
that loaded before it. If another package vendors the same module at a
different version, the load of the new package fails:

```
package `reports` (tenant `acme`) vendors the module `yaml` at version 6.0.2
(PyYAML 6.0.2), and package `billing` (tenant `acme`), loaded before it in this
process, vendors `yaml` at version 5.4.1 (PyYAML 5.4.1), which is already
imported. One Python interpreter holds one version of a module, so package
`reports` (tenant `acme`) is not loaded. Vendor the same version in both
packages, or run them on different agents.
```

The package that loaded first continues to run. Two packages that vendor the
same version share one copy. To run both versions, give the packages to
different agents.

A process keeps the modules that it imported, and the vendor folders on its
`sys.path`, until it stops. Do these steps to move two packages to a new
version of a shared library:

1. Publish both packages with the new version.
2. Restart the processes that load them: the agents, and the server if it runs
   tasks itself.

The comparison reads the versions from the `.dist-info` folders that the build
writes. The comparison does not find these conflicts:

- A namespace package: a top-level folder that more than one distribution
  shares, such as `google`.
- A `vendor/` folder with no `.dist-info` folders.
- A shared library that two different modules each contain.
- A new version of the same package that changes a vendored version.

### Size

The server accepts a package up to its upload limit. The default is 100 MiB.
Set it with `--max-package-bytes` or `CLOACINA_MAX_PACKAGE_BYTES` on
`cloacina-server`. If an upload is over the limit, the server refuses it with
status 413. The error names the size of the upload and the limit.

With `--vendor`, each platform adds its own copy of the dependencies to the
archive. `--arch` vendors for one architecture. A package that the compiler
vendors contains only the source and a lock file, so it is small.

There are also limits on what an archive unpacks to: 500 MiB, 10,000 files and
folders, and 10 times the size of the archive. You can change the first limit
with `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES`, in bytes. The
other two limits are fixed. `package validate` and `package pack` refuse a
package source that is over the first two limits. The server refuses an
archive that is over a limit.

Each process that unpacks the archive reads the setting. Thus a package over
500 MiB needs the same value in each process:

| Process | How to set it |
|---|---|
| `cloacina-server` | `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES` (with `--max-package-bytes` when the archive is over 100 MiB) |
| `cloacina-compiler` | `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES` |
| `cloacina-agent` | `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES`. An agent that the fleet actuator of the server starts gets the value of the server. |
| `cloacinactl package validate`, `pack`, `publish` | `--max-unpacked-bytes` or `CLOACINA_MAX_UNPACKED_BYTES` |
| `cloacinactl daemon`, `cloacinactl server start`, an embedded engine | `CLOACINA_MAX_UNPACKED_BYTES` |

For example, take a package with pyarrow, duckdb and pyiceberg, vendored with
`--vendor` for both architectures. It is 549 MiB unpacked, in a 157 MiB
archive. It needs `CLOACINA_MAX_UNPACKED_BYTES=629145600` (600 MiB) in each
process. It also needs `CLOACINA_MAX_PACKAGE_BYTES=209715200` (200 MiB) on the
server.

When the compiler vendors, the limits apply to the set of each platform
separately. The three limits and the setting are the same. For that example,
the set of one architecture is 286 MiB unpacked, in an 81 MiB archive. This is
under the defaults. The compiler refuses a set that is over a limit, and the
build error gives the size.

### A `vendor/` folder that you fill yourself

A package with a `vendor/` folder and no `[metadata.vendored]` table loads.
The loader puts `vendor/` itself on `sys.path`, and the compiler does not
change the package. A build without `--vendor` does not change the folder.
`--no-lock` also writes no lock file. The loader refuses the package if it
holds a wheel or a compiled file for a different platform.

:::caution[Stdlib Shadowing]
The loader **rejects** a package that shadows a module of the Python standard
library. You cannot vendor modules with stdlib names such as `os`, `sys`,
`json`, `pathlib` or `subprocess`. This rule prevents code injection.

The blocked modules are: `os`, `sys`, `subprocess`, `shutil`, `socket`,
`http`, `urllib`, `ctypes`, `importlib`, `pathlib`, `io`, `json`, `pickle`,
`marshal`, `code`, `codeop`, `compile`, `compileall`, `builtins`, `signal`,
`multiprocessing`, `threading`, `tempfile`, `glob`, `fnmatch`.
:::

## Step 4: Test Before You Make the Package

You can run a module with bare decorators in the process. To do this, give the
workflow context that the loader gives. Put the **import** in a
`WorkflowBuilder` with the same name as your `workflow_name`:

```python
import cloaca

# WorkflowBuilder here stands in for the loader's context (in-process only —
# it is NOT part of the packaged module).
with cloaca.WorkflowBuilder("data_pipeline"):
    import data_pipeline.tasks   # bare @cloaca.task decorators register here

runner = cloaca.DefaultRunner("sqlite://:memory:")
try:
    result = runner.execute("data_pipeline", cloaca.Context())
    assert result.status == "Completed"
finally:
    runner.shutdown()
```

## Step 5: Build the Package

1. Optional: check the layout. `cloacinactl package validate` does the same
   schema, `workflow/` and `entry_module` checks as the server. It checks a
   source directory or a packed archive, and it does not upload:

   ```bash
   cloacinactl package validate .
   ```

2. If the package has dependencies (Step 3), run `cloacinactl package build .`.
   `pack` refuses dependencies that have no lock file and no `vendor/` folder.
3. Run `cloacinactl package pack`. It reads `package.toml`, does the same
   validation, and writes the `.cloacina` archive:

   ```bash
   cloacinactl package pack . --out data-pipeline-1.0.0.cloacina
   ```

   Without `--out`, `pack` writes `<dir>/<name>.cloacina`. To sign the
   archive, add `--sign <KEY_FILE>`.

A `.cloacina` package is a tar archive with bzip2 compression. It contains
`package.toml` and the `workflow/` tree. If they exist, it also contains
`pyproject.toml`, `requirements.lock` and `vendor/`. All the files are in one
`<name>-<version>/` top-level directory:

```
data-pipeline-1.0.0.cloacina
└── data-pipeline-1.0.0/
    ├── package.toml
    ├── pyproject.toml          # if present
    ├── requirements.lock       # if present
    ├── workflow/
    │   └── data_pipeline/
    │       └── tasks.py
    └── vendor/                 # if present
        ├── aarch64-linux/
        └── x86_64-linux/
```

:::note[Pack stops immediately on a bad layout]
If the module tree is not in `workflow/`, or `entry_module` does not resolve
to a module there, `pack` fails immediately. You do not wait for the server
to reject the upload. The same parse rejects `package_type` and
`[[metadata.triggers]]`.
:::

<details>
<summary>Build the archive yourself (no <code>cloacinactl</code>)</summary>

The archive is a plain bzip2 tar. Thus you can build it with standard tools:

```bash
name=data-pipeline
version=1.0.0
prefix="$name-$version"

stage="$(mktemp -d)/$prefix"
mkdir -p "$stage"
cp package.toml "$stage/"
cp -R workflow "$stage/"
[ -f pyproject.toml ] && cp pyproject.toml "$stage/"
[ -f requirements.lock ] && cp requirements.lock "$stage/"
[ -d vendor ] && cp -R vendor "$stage/"

tar -cjf "$name-$version.cloacina" -C "$(dirname "$stage")" "$prefix"
```

</details>

## Step 6: Deploy

### To the Daemon

Copy the `.cloacina` file into a watched directory of the daemon:

```bash
cp data-pipeline-1.0.0.cloacina ~/.cloacina/packages/
```

The reconciler of the daemon finds the file and extracts the archive. It
imports your `entry_module`, registers the tasks and registers the workflow.

A daemon has no compiler. Thus a package with dependencies for a daemon must
contain them. Build it with `--vendor` and the platform of the daemon. For a
Mac with Apple silicon, use `--platform aarch64-macos`.

### To the Server

Upload the package with the HTTP API, or with `cloacinactl package upload`:

```bash
curl -X POST \
  -H "Authorization: Bearer $API_KEY" \
  -F "file=@data-pipeline-1.0.0.cloacina" \
  https://cloacina.example.com/v1/tenants/my_tenant/workflows
```

## External Configuration with var/var_or

Use `cloaca.var()` and `cloaca.var_or()` to read configuration at runtime.
Do not put the values in the code:

```python
# Resolved from CLOACINA_VAR_DATA_SOURCE environment variable
source = cloaca.var("DATA_SOURCE")

# With a default fallback
timeout = cloaca.var_or("FETCH_TIMEOUT", "30")
```

Set the variables on the host of the daemon or the server:

```bash
export CLOACINA_VAR_DATA_SOURCE=postgres://analytics:pass@host/warehouse
export CLOACINA_VAR_FETCH_TIMEOUT=60
```

See [Variable Registry](../variable-registry/) for more information.

## Troubleshooting

### "Missing workflow source directory"

Your module tree must be in a `workflow/` directory at the package root. The
loader rejects a module at the top level (`<pkg>/<module>/`). Move it to
`<pkg>/workflow/<module>/`.

### "unknown field `package_type`" (or another `[metadata]` key)

`[metadata]` has a closed schema. Remove `package_type`,
`[[metadata.triggers]]`, and all other keys that are not in the table of
Step 1.

### `entry_module` does not resolve

`entry_module` is a dotted path **relative to `workflow/`**. Make sure that
the directory agrees with it. For example, `entry_module = "data_pipeline.tasks"`
needs `workflow/data_pipeline/tasks.py`. Make sure that the `__init__.py`
files exist.

### "Python import for '...' timed out after 60s"

The loader stops an import after 60 seconds. To change the limit, set
`CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS` to a number of seconds. Code at module
level must not block. Move slow initialization into the task functions.

### "requires Python …, and this host runs Python …"

`requires_python` in `package.toml` excludes the Python of the process that
loads the package. Change `requires_python`. Or run the package on agents
with a Python that it allows.

### "has dependencies vendored for Python …"

The dependencies in `vendor/` are for a Python `major.minor` that is not the
Python that loads the package. Build again with
`cloacinactl package build --python-version <MAJOR.MINOR>`.

### "pins dependencies in requirements.lock and has no vendored dependencies for this platform"

You published the package with a lock file and no `vendor/` folder. The
process that loads it has no set for its platform. There are two causes:

- The compiler does not vendor for this platform. Add the platform to the
  `--python-platform` setting of the compiler, and publish the package again.
- Nothing vendored the package: for example, a daemon or a filesystem
  registry. Build the package with `--vendor`.

### "declares dependencies in pyproject.toml … and has no requirements.lock"

Run `cloacinactl package build .` to write the lock file. Then publish again.
`cloacinactl package validate`, the upload of the server and the compiler do
the same check. The server returns status 400 with the code
`python_dependencies_not_locked`.

The server also returns this code for an
error about a line of `requirements.lock`. Such a line is an option, a URL, a
path or a pin with no `--hash`. It can also be a missing pin for a dependency
of `pyproject.toml`.

### "has native dependencies vendored for …, and none for this platform"

The package has compiled dependencies and no `vendor/<platform>/` folder for
the platform that loads it. Build again and name each platform that runs it
(`--arch both`, or `--platform` for each platform).

### "vendors the module … at version …, and package …"

Two packages in one process vendor different versions of one library. See
"Two packages, one library, different versions" in Step 3.

### "package too large"

The archive is larger than the upload limit of the server. See "Size" in Step
3.

### "shadows Python stdlib module"

Remove or rename each vendored module that has the name of a Python standard
library module (see the blocked list above).

### "Empty package: importing '...' registered no tasks and no reactors"

Tasks must register at **import time**, with **bare `@cloaca.task`
decorators at module level**. The loader makes the workflow context from
`workflow_name`. Do *not* put the tasks in a `WorkflowBuilder`: it hides the
context of the loader, and the package has no tasks. The loader also does not
find tasks in a function or in an `if __name__ == "__main__"` block. The
`WorkflowBuilder` of Step 4 is only for a run in the process. It is not part
of the package.

## See Also

- [Creating Your First Package](../../service/creating-your-first-package/) — scaffold this layout with `cloacinactl package new`
- [Package Format](../../../explanation/engine/package-format/) — `.cloacina` archive structure
- [Running the Daemon](../running-the-daemon/) — deploy to the local scheduler
- [Deploying the API Server](../../service/deploying-the-api-server/) — deploy to the HTTP server
