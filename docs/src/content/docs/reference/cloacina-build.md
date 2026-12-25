---
title: "`cloacina-build` and `build.rs`"
description: "What the build helper cloacina-build does, which Rust crates need a build.rs that calls it, and what a binary does without it"
sidebar:
  order: 32
  label: "cloacina-build and build.rs"
---

`cloacina-build` is a helper crate for a build script (`build.rs`). It has
one function, `cloacina_build::configure()`. The function gives the linker
the folder of the Python shared library, so that a binary that embeds Python
finds the library when it starts.

Most Rust crates that use Cloacina do not need it.

## Which crates need it

| Your crate | `build.rs` with `configure()` |
|---|---|
| A program that embeds the engine. It depends on `cloacina`. | Not necessary. `cloacina` does not link Python. |
| A package for the server. It depends on `cloacina-workflow` and `cloacina-workflow-plugin`. | Not necessary. The compiler adds the build settings of a package, and `cloacinactl package new` writes no `build.rs`. |
| A binary, or a crate with tests, that depends on `cloacina-python`. | Necessary. |

`cloacina-python` is the crate that embeds the Python interpreter, through
PyO3. The Python bindings are in that crate and not in `cloacina`: see
[Python Runtime Architecture](../../explanation/embed/python-runtime-architecture/).
In the repository, these crates have the build script: `cloacina-python`
(for its tests), `cloacina-server`, `cloacina-compiler`, and `cloacinactl`
when its `python` feature is on.

The crate that links the binary must have the build script. Cargo applies a
linker argument from a build script only to the targets of the same package.
Thus the build script of `cloacina-python` cannot set the argument for a
binary of a different crate.

The example crates in `examples/` have the same `build.rs`. They do not
depend on `cloacina-python`, so they do not need the file.

## The build script

Add the helper as a build dependency:

```toml title="Cargo.toml"
[build-dependencies]
cloacina-build = "0.15"
```

Then make `build.rs` next to `Cargo.toml`:

```rust title="build.rs"
fn main() {
    cloacina_build::configure();
}
```

## What `configure()` does

1. It finds the library folder of Python.
   - If your crate depends on `pyo3` directly, it uses the interpreter
     configuration of PyO3. It also emits the `cfg` flags of PyO3 (for
     example `Py_3_9`) for your crate.
   - If not, it asks the interpreter for the `LIBDIR` value of `sysconfig`.
     The interpreter is the value of `PYO3_PYTHON`, or `python3`.
2. It prints `cargo:rustc-link-arg=-Wl,-rpath,<folder>`. The linker writes
   the folder into the binary as a runtime search path (rpath). For a
   framework build of Python on macOS, the folder is the one that holds
   `Python3.framework`.

If no interpreter answers, the function prints nothing and the build
continues.

The function sets nothing else. It does not set a crate type or a Cargo
feature, and it has no effect on the code that the macros generate.

## Without the build script

A crate that does not link Python builds and runs the same with or without
the file.

A binary that links `cloacina-python` builds without the file. The fault
shows when the binary starts, and only when the loader cannot find the Python
library without an rpath. With a framework build of Python on macOS (the
Python of the Xcode command line tools is one), the binary stops before
`main`:

```text
dyld[4242]: Library not loaded: @rpath/Python3.framework/Versions/3.9/Python3
  Referenced from: <...> /path/to/your-binary
  Reason: no LC_RPATH's found
```

Add the build script and build again.
