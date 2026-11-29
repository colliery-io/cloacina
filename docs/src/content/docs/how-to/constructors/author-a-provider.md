---
title: "Author a Constructor Provider"
description: "How to write a provider crate that ships one or more constructor members in one WASM component, and use a member by name with capability grants."
sidebar:
  order: 10
---

A **provider** is a set of constructor members in one crate. For the WASM
tier, the crate compiles to one WebAssembly (WASM) component. This guide shows
how to write a provider, and how a workflow uses one of its members by name.

One provider crate can have **many** constructors. They share one component and
one `provider.json` index. A workflow selects one member with
`constructor = "<name>"`. A provider with one constructor is a set of one.

## The authoring model

- **A provider is a set of members.** Write each member with `#[constructor]` in
  one crate. Then declare the provider with one `constructor_provider!(...)`.
- **`from` names the provider crate. `constructor` names the member.** In the
  workflow, `from = "<provider crate>"` finds the provider package, and
  `constructor = "<name>"` selects the member.
- **The provider name is the Cargo package name of the provider crate.** The
  compiler uses this name to find the Cargo dependency. The loader uses the same
  name to find the provider package.
- **Naming convention.** Name the crate `cloacina-provider-<name>`, for example
  `cloacina-provider-fs`. The provider name defaults to the crate name. This
  convention helps people find providers. The code does not enforce it.
- **More members cost nothing in the interface.** All members of one kind share
  one fidius interface. The `configure` payload carries the name of the selected
  member.

## 1. Write the members

Each member is a struct and one body method for its kind. Each field has one of
these attributes:

- `#[config]`: the workflow binds the value one time, when the loader loads the
  instance.
- `#[param(required)]` or `#[param(optional)]`: the member reads the value from
  the runtime context. Only `kind = task` members can have `#[param]` fields.

```rust
use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

#[constructor(kind = task, name = "read_file", version = "0.1.0")]
pub struct ReadFile {
    #[config]
    path: String,
}
impl ReadFile {
    fn execute(&self) -> Result<(), ConstructorError> {
        let contents = std::fs::read_to_string(&self.path)
            .map_err(|e| ConstructorError::msg(format!("read {}: {e}", self.path)))?;
        self.set("contents", contents);
        Ok(())
    }
}

#[constructor(kind = task, name = "write_file", version = "0.1.0")]
pub struct WriteFile {
    #[config]
    path: String,
    #[param(required)]
    contents: String,
}
impl WriteFile {
    fn execute(&self) -> Result<(), ConstructorError> {
        std::fs::write(&self.path, &self.contents)
            .map_err(|e| ConstructorError::msg(format!("write {}: {e}", self.path)))?;
        self.set("written_bytes", self.contents.len() as i64);
        Ok(())
    }
}
```

`#[constructor]` accepts these arguments: `kind`, `mode`, `name`, `version`,
`contract`, `fidius_crate`, `interface`, `interface_version`, `description` and
`author`.

## 2. Declare the provider

Use one `constructor_provider!` in each crate. It puts the members in the
component, grouped by kind, and makes the `provider.json` index.

```rust
constructor_provider!(
    task = [ReadFile, WriteFile],
    // Other kinds: trigger = [...], accumulator = [...], reactor = [...],
    // stream_accumulator = [...].
);
```

The macro accepts these arguments: `name`, `version`, `component`, `contract`,
`fidius_crate`, `task`, `trigger`, `accumulator`, `reactor` and
`stream_accumulator`. If you do not set `name`, it is the Cargo package name of
the crate (here `cloacina-provider-fs`). If you do not set `version`, it is the
Cargo package version. A workflow's `from` refers to the name and the version.

The crate has `crate-type = ["cdylib", "rlib"]`. It also has a small host binary,
`emit_manifest`, that prints `__provider_manifest()`. The packaging step reads
that output to write `provider.json`.

## 3. Distribute the provider

**Usually, you do not package the provider yourself.** Publish the provider as
a normal Cargo crate, on crates.io, in git or at a path. A packaged workflow
lists the provider crate as a dependency and uses a member. The **compiler**
then finds the crate in the dependency graph and builds it to `wasm32-wasip2`.
It puts the result in the workflow package. See
[Consume a Constructor Provider](../consume-a-provider/).

You still pack and upload the **workflow** package as usual. You do not need to
package the provider and stage it on the server: the provider goes in the
workflow package.

For the **embedded** path, with no server and no compiler, package the provider
yourself:

```bash
cloacinactl constructor package ./cloacina-provider-fs --sign-key key.secret
```

This command does these steps:

1. It builds the crate to `wasm32-wasip2`.
2. It writes `provider.json` with the two members.
3. It makes a `runtime = "wasm"` package.
4. If you give `--sign-key`, it signs the package.
5. It writes an archive, for example `cloacina-provider-fs-0.1.1.cloacina`, and
   prints its path.

Put the archive on a provider search path. The loader reads the search path from
`set_provider_search_path`, then from `CLOACINA_PROVIDER_PATH`. The default is
the `providers` folder of the current directory.

| Flag | Default | Effect |
|---|---|---|
| `<crate_dir>` | (required) | The provider crate. |
| `--out <path>` | none | The output path of the archive. |
| `--sign-key <path>` | none | The key that signs the package. Without it, the package is unsigned. |
| `--manifest-bin <name>` | `emit_manifest` | The binary that prints the provider manifest. |
| `--debug` | off | Build in debug mode. The default is a release build. |
| `--native` | off | Build a native provider (see below). |

## 4. Use a member with grants

In a `#[workflow]`, each `constructor!(...)` node makes an instance of ONE
member. The workflow gives the `config` values by name and the `grants`.
With no grants, the sandbox reaches nothing. The constructor code is the same for each
workflow that uses it. Only the grants control what the sandbox can reach.

```rust
#[workflow(name = "granted")]
pub mod granted {
    use super::*;

    constructor!(
        id = "reader",
        from = "cloacina-provider-fs@0.1.1",
        constructor = "read_file",
        config = { path = "/data/secret.txt" },
        grants = { fs = ["ro:/data"] },   // Without grants, the sandbox denies the read.
    );
}
```

To select the other member, change `constructor = "..."`:

```rust
constructor!(
    id = "writer",
    from = "cloacina-provider-fs@0.1.1",
    constructor = "write_file",
    config = { path = "/data/out.txt" },
    grants = { fs = ["rw:/data"] },
    dependencies = ["seed"],             // An upstream task gives the `contents` param.
);
```

`read_file` and `write_file` come from the **same** provider package and
component. The loader gets the package one time, and the two members work
independently.

The `@<version>` suffix is a version pin, and the compiler and the loader both
enforce it. The pin matches the same version, or a version that starts with
the pin and a dot. Thus `@0.1` matches 0.1.x but not 0.10.x. If the version is
different, the build and the load fail, and the error names both versions.

## Native providers: the trusted tier

Some providers cannot be WASM. For example, a provider that uses a native C
library (librdkafka, a database driver, a GPU runtime) has no `wasm32-wasip2`
target. Such a provider can be **native**: a host cdylib that the engine loads
in its own process.

The two tiers differ in trust only:

| | **wasm** (default) | **native** |
|---|---|---|
| Runs as | a sandboxed component | an in-process cdylib (`dlopen`) |
| Capability grants | **enforced** (closed by default) | **advisory only** |
| Trust required | none: the sandbox contains it | the same as for a packaged Rust workflow cdylib |
| Can use C dependencies | no | yes |

`cloacinactl constructor package` prints the tier. At load, the loader logs
`loaded NATIVE constructor provider (trusted, unsandboxed in-process; grants advisory)`.
Deploy a native provider only from a source that you trust with host code.

A native provider needs three declarations that the WASM form does not need:

```toml
# Cargo.toml
[package.metadata.cloacina]
runtime = "native"        # The compiler builds a host cdylib.

[features]
default = ["native"]      # Turns on the native code that the macros make.
native = []

[dependencies]
# The fidius HOST SDK (not the guest SDK, which is for wasm32 only).
fidius-core = "0.5"
fidius-macro = "0.5"
rdkafka = "0.39"          # The C dependency goes in the provider.
```

To package it yourself, add `--native`:

```bash
cloacinactl constructor package ./cloacina-provider-kafka --native --sign-key key.secret
```

### Log lines of a native provider

A native provider logs with the `tracing` macros or the `log` crate, as all
Rust code does. The process that loads the provider writes each line. It uses
its own logger and filter, in the span of the call. Thus a line of a task
member carries the IDs of the task. The native code of `constructor_provider!`
sets this up at load. The provider does not set a subscriber or a logger.

- A line from the `source` iterator of a stream accumulator has no IDs, because
  the iterator runs on its own thread.
- A provider that you built against a `cloacina-constructor-contract` with no
  `host_log` module writes no lines. Build it again against the current
  `cloacina-macros` and `cloacina-constructor-contract`.
- `println!` and `eprintln!` go to the stdout and the stderr of the process.
- The engine does not write the log lines of a wasm provider.

## Stream accumulators: sources that own the loop

A per-event accumulator (`kind = accumulator`) changes one event for each
`ingest` call. An event **source**, for example a Kafka consumer or a socket
listener, owns its loop. Declare it with `mode = stream`. Write one `source`
method that returns an iterator of boundary JSON strings:

```rust
#[constructor(kind = accumulator, mode = stream, name = "kafka_source", version = "0.1.0")]
pub struct KafkaSource {
    #[config] broker: String,
    #[config] topic: String,
    #[config] group: String,
}

impl KafkaSource {
    fn source(&self) -> impl Iterator<Item = String> {
        // Make the consumer from the bound config. The iterator OWNS it
        // (an `-> impl Iterator` return cannot borrow `&self`). When the
        // engine drops the stream, the consumer stops.
        let consumer = connect(&self.broker, &self.topic, &self.group);
        std::iter::from_fn(move || match consumer.poll(POLL_TIMEOUT) {
            Some(Ok(msg)) => Some(payload_string(msg)), // One boundary event.
            Some(Err(e))  => { log(e); Some(String::new()) } // Keepalive.
            None          => Some(String::new()),            // Keepalive.
        })
    }
}

constructor_provider!(
    stream_accumulator = [KafkaSource],
);
```

`connect`, `payload_string`, `log` and `POLL_TIMEOUT` are your own code.
A stream accumulator member cannot have `#[param]` fields.

Obey these two rules:

- **The source can block.** The engine reads a native stream on a separate OS
  thread. A `poll()` that blocks does not stop the async runtime.
- **Return `""` when a poll times out.** The engine skips an empty string. It is
  a *keepalive tick*: it lets an idle stream see a shutdown within one poll
  interval. Without it, the thread can wait forever.

Stream accumulators work only in native providers. For a complete
implementation, see `providers/cloacina-provider-kafka`.

## Worked examples

- `providers/cloacina-provider-fs` is the `cloacina-provider-fs` provider.
- `examples/constructor-contract/fs-grant-demo` uses it in three workflows: a
  read with a grant, a read with no grant, and a write with the second member.
  Run it with `cargo run` in the demo crate.
- For the native tier and a stream accumulator, see
  `providers/cloacina-provider-kafka`. The
  `examples/features/computation-graphs/cg-feature-tour` example uses it. Run
  that example with `angreal demos features cg-feature-tour`.

The [Seed Providers](../../../explanation/primitives/constructors/seed-providers/)
give one provider for each primitive kind. They are the reference
implementations for each kind: `cloacina-provider-sensor` for a trigger,
`cloacina-provider-extract` for an accumulator and `cloacina-provider-quorum`
for a reactor. Their source is in `examples/constructor-contract/`.
