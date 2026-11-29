---
title: "Consume a Constructor Provider"
description: "Use a provider member in a packaged workflow, in Rust or Python, and let the compiler put the provider in the package."
sidebar:
  order: 20
---

This guide is about the **consumer** side. It shows how a packaged workflow uses
a provider member, so that the member ships, loads and runs with no staging by
an operator. To write the provider itself, see
[Author a Constructor Provider](../author-a-provider/).

In short: **declare the provider as a dependency and use a member by name. The
compiler then puts each provider that the package needs in the package.**

## Rust: a Cargo dependency and `constructor!`

The provider is a normal Cargo dependency of the workflow crate:

```toml
[dependencies]
cloacina-provider-fs = "0.1"           # crates.io, or { path = ... } or { git = ... }
```

In a `#[workflow]`, each `constructor!(...)` node makes an instance of one
member:

```rust
#[workflow(name = "constructor_demo")]
pub mod constructor_demo {
    use super::*;

    constructor!(
        id = "reader",
        from = "cloacina-provider-fs@0.1.1",
        constructor = "read_file",
        config = { path = "/etc/hostname" },
        grants = { fs = ["ro:/etc"] },
    );

    #[task(id = "summarize", dependencies = ["reader"])]
    pub async fn summarize(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let contents = context.get("contents").and_then(|v| v.as_str()).unwrap_or("").to_string();
        context.insert("bytes", serde_json::json!(contents.len()))?;
        Ok(())
    }
}
```

`constructor!` accepts these fields: `id`, `from`, `constructor`, `config`,
`dependencies`, `grants` and `runtime`. `id`, `from` and `constructor` are
required.

When the compiler builds the package, it does these steps:

1. It finds each `constructor!` and each `#[reactor(... from = ...)]` in the
   source.
2. It finds each named provider in the **resolved Cargo graph** of the crate.
3. It builds the provider to a `wasm32-wasip2` component.
4. It puts the packed provider in the workflow package.

If a provider is **not** a dependency, the build fails. The build also fails if
the graph does not have the pinned version. The error does not wait until the
load.

## Python: `[metadata.providers]` and `cloaca.constructor`

A Python package has no Cargo manifest. Thus you declare the providers in
`package.toml`. For a Python package, this section is the only source of the
provider dependencies:

```toml
[metadata.providers]
cloacina-provider-fs = "0.1.1"
# Or a detailed spec, in the same forms as a Cargo dependency:
# cloacina-provider-fs = { path = "/workspace/providers/cloacina-provider-fs" }
# cloacina-provider-fs = { git = "https://github.com/...", tag = "v0.1.1" }
```

In the workflow module, add a member as you add a task:

```python
import cloaca

cloaca.constructor(
    id="reader",
    from_="cloacina-provider-fs@0.1.1",
    constructor="read_file",
    config={"path": "/etc/hostname"},
    grants={"fs": ["ro:/etc"]},
    runtime="wasm",  # Optional trust-tier pin. See Capability Grants.
)

@cloaca.task(dependencies=["reader"])
def summarize(context):
    contents = context.get("contents") or ""
    context.set("bytes", len(contents))
    return context
```

`cloaca.constructor` takes `id`, `from_`, `constructor`, and the optional
`config`, `grants`, `dependencies` and `runtime`.

The compiler makes a temporary Cargo project from the declared specs. It builds
each provider and puts it in the package. The result is the same as for Rust.
If a `cloaca.constructor` names a provider that is not in
`[metadata.providers]`, the import of the module fails at load. The loader does
not look for the provider in the providers of another package.

## Version pins

The `@version` suffix on `from` is optional. If you give it, the compiler and
the loader both enforce it. The pin matches the same version, or a version that
starts with the pin and a dot:

| Pin | Matches | Does not match |
| --- | --- | --- |
| `@0.1.0` | 0.1.0 only | 0.1.1 |
| `@0.1` | 0.1.x | 0.10.x |
| `@1` | 1.x.y | 10.x.y |

If the version does not match, the error names the pinned version and the
resolved version. Semver operators (`^`, `~`, ranges) do not work. Use a
segment prefix.

## What happens at load and at run time

- The reconciler of the server unpacks the providers of the package. It
  resolves each declared node **before** it builds the workflow. If a package
  declares constructor nodes but carries no providers, the load fails.
- The agents do the same. Each agent gets the providers from the server,
  addressed by content, with the artifact. It resolves the nodes in its own load
  path. Thus a constructor workflow needs no change to run on the agent fleet.
- The node runs in a WebAssembly System Interface (WASI) sandbox. The `grants`
  of the workflow set what the sandbox can reach. With no grant, the sandbox
  reaches nothing. See
  [Capability Grants](../../../explanation/primitives/constructors/grants/).
- **The loader checks the trust tier before it loads anything.** The sandbox
  enforces `grants` on a WASM provider. On a native provider, `grants` are
  advisory only. Thus, if you declare `grants` and the provider resolves to
  native, the load fails. To accept this, set `runtime = "native"`.
- `runtime = "wasm"` or `runtime = "native"` on `constructor!(...)`,
  `cloaca.constructor(...)` or `#[reactor(...)]` pins the tier. If the resolved
  provider has a different tier, the load fails, and the error names both
  tiers.
- A minor release can change the plugin interface. After such a release, a
  Rust package that you built for the old interface does not run on the new
  agents. To fix this, change the `cloacina` pin to the new minor version and
  publish the package again. `cloacinactl package list --needs-new-build` names
  the packages that need this. See the next section.

## After a release that changes the plugin interface

A Rust package is a library that you build against one version of the
Cloacina plugin interface. A minor release can change that version. If it
does, its changelog says so under "Upgrade notes". After the upgrade, these
things occur:

1. The compiler checks each Rust package in service. If a package has the old
   interface, the compiler builds it again one time, from its kept source. It
   uses the crates that the pins of the package resolve to. The package stays
   in service during the build.
2. If the new build has the new interface, the package runs. You do not need
   to publish it again. This occurs when the pin allows the new minor version.
3. If the new build has the old interface again, the compiler marks the package
   as one that needs a new publish. This occurs, for example, with
   `cloacina = "0.12"` in `Cargo.toml`, or a `Cargo.lock` that holds the old
   crates. The mark names the interface of the build, the interface that the
   release loads, and the step to do. The compiler does not build the package
   again.
4. A marked package stays in service. During a rolling upgrade, the agents of
   the old release still run it. When all live agents of its tenant and pool
   load another interface, its tasks fail at once. The failure gives the
   reason and the step, and the task does not retry. If the pool has no live
   agent, a task waits, as all tasks do.

To fix each marked package, do these steps:

1. Change the `cloacina` pin in its `Cargo.toml` to the new minor version.
2. Update `Cargo.lock`.
3. Publish the package again.

You can see the marks here:

- `cloacinactl package list --needs-new-build`: the packages of the tenant.
- `cloacinactl package list --needs-new-build --all-tenants`: the packages of
  all tenants. This needs a platform admin API key. It reads
  `GET /v1/packages/needs-new-build`.
- The package list and the package detail of the API: the fields
  `plugin_interface_version` and `needs_new_build` of each package.

Python packages have no plugin interface, so they are not on the list.

## Stream accumulators from a provider

A provider can **supply** the `stream` accumulator of a computation graph. The
host then does not need compiled backend code for it. In `package.toml`, add the
routing keys `provider` and `constructor` to the accumulator config. Declare
the provider under `[metadata.providers]`:

```toml
[[metadata.accumulators]]
name = "ticks"
accumulator_type = "stream"

[metadata.accumulators.config]
provider = "cloacina-provider-kafka"   # Routing: the provider in the package.
constructor = "kafka_source"           # Routing: the member.
broker = "{{ KAFKA_BROKER }}"          # A #[config] field of the member, by name, with a template.
topic = "tour.ticks"
group = "my-consumer-group"

[metadata.providers]
cloacina-provider-kafka = "0.1"        # crates.io, { git = ... } or { path = ... }
```

`[metadata.providers]` works for **both** languages:

- For a Python package, it is the only way to declare a provider.
- For a Rust package, it adds to the `constructor!` references that the
  compiler finds in the source. Use it when the provider must not be in the
  Cargo graph of your crate. A native rdkafka provider is the usual case.

The compiler builds each declared provider for its own runtime (a WASM
component or a native cdylib). It puts the provider in the package. The
reconciler stages the provider. The source of the accumulator then sends its
events directly into the boundary channel of the graph.

The loader binds the config values **by name** to the `#[config]` fields of the
member. An unknown key or a missing key makes the load fail, and the error names
the key. The loader fills a `{{ VAR }}` template from the `CLOACINA_VAR_<VAR>`
environment variable of the process that loads the package. Native providers
are the trusted tier. See the trust-tier table in
[Author a Constructor Provider](../author-a-provider/).

For a complete example, see
`examples/features/computation-graphs/cg-feature-tour`. Run it with
`angreal demos features cg-feature-tour`: real Kafka messages fire the graph
through the native provider in the package.

## What a server accepts

A server without single trust runs no tenant code in its own process (see the
[security model](../../../explanation/service/security-model/#tenant-code-and-the-server-process)).
For providers, this means:

| Use | On a server |
|---|---|
| A constructor node (WASM or native provider) | Loads. The node is a task and runs on an agent of the tenant. |
| A stream accumulator on a native provider | Refused, because the server would open the provider in its own process. |

A refused package gets `build_status` `failed`, and `build_error` names the
provider. Native providers load in the process in these cases: on a server
with `--single-trust`, in embedded use and in the daemon.

## Embedded (no server)

An embedded runner does not use the providers in a package. It finds `from` on a
provider **search path**. Put the provider packages there, for example with
`cloacinactl constructor package` and an unpack. The
`examples/constructor-contract/fs-grant-demo` example shows the full embedded
flow.

The loader selects the search path in this order, highest first:

1. The **per-load scope**: the directory that a host staged for the package that
   it loads. The reconciler of the server sets this scope. It is per package,
   and thus per tenant. The loader never shares it.
2. The process-wide override from `set_provider_search_path`.
3. The `CLOACINA_PROVIDER_PATH` environment variable.
4. The `providers` folder of the current directory.

`set_provider_search_path` is for embedded use and single-tenant use only.
A multi-tenant host must not use it. With it, each tenant finds `from` in the
same directory. Thus the providers of one tenant are visible to the constructor
nodes of another tenant.

A multi-tenant host gives each load its own scope:

- The `*_in` entry points of the loader take the directory as an argument.
- `ScopedProviderSearch` sets the directory for call sites that cannot take an
  argument, for example `cloaca.constructor(...)` in Python.

A package with no providers gets a scope that skips level 2. Thus it cannot get
the staged providers of another load.
