---
title: "Consume a Constructor Provider"
description: "Use a provider member in a packaged workflow, in Rust or Python, and let the compiler put the provider in the package."
sidebar:
  order: 20
---

This guide shows how a packaged workflow uses a provider member. Declare the provider as a dependency and use a member by name. The compiler then puts each provider that the package needs in the package, with no staging by an operator. To write the provider itself, see [Author a Constructor Provider](../author-a-provider/).

## Rust: a Cargo dependency and `constructor!`

The provider is a normal Cargo dependency of the workflow crate:

```toml
[dependencies]
cloacina-provider-fs = "0.1"           # crates.io, or { path = ... } or { git = ... }
```

A provider with a `path` must be inside the folder of the package, for example
`{ path = "cloacina-provider-files" }` for `my-package/cloacina-provider-files/`.
The compiler gets an archive of the package folder only. `cloacinactl package
validate` and `pack` refuse a path that leaves the folder. For a provider that
is not in the folder, see
[One folder](../../service/creating-your-first-package/#one-folder).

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

    // A #[task(dependencies = ["reader"])] reads "contents" from the context.
}
```

`constructor!` requires `id`, `from` and `constructor`, and accepts `config`,
`dependencies`, `grants` and `runtime`.

The compiler finds each `constructor!`, each `#[reactor(... from = ...)]` and each `#[trigger(... from = ...)]` in the source. It finds each named provider in the **resolved Cargo graph** of the crate. It builds the provider to a `wasm32-wasip2` component (or `wasm32-wasip3`, when the provider sets `wasm-target`) and puts it in the workflow package. If a provider is **not** a dependency, or the graph does not have the pinned version, the build fails.

The rule is the same for a native provider. For a `from = ...` reference in a Rust package, an entry in `[metadata.providers]` does not replace the Cargo dependency. Set `default-features = false` on the dependency of a native provider, so that the host code of the provider is not in the workflow library:

```toml
[dependencies]
cloacina-provider-acme = { version = "0.1", default-features = false }
```

## Python: `[metadata.providers]` and `cloaca.constructor`

A Python package has no Cargo manifest. Thus you declare the providers in
`package.toml`. For a Python package, this section is the only source of the
provider dependencies:

```toml
[metadata.providers]
cloacina-provider-fs = "0.1.1"
# Or a detailed spec, in the same forms as a Cargo dependency:
# cloacina-provider-fs = { git = "https://github.com/...", tag = "v0.1.1" }
# cloacina-provider-fs = { path = "/workspace/providers/cloacina-provider-fs" }
```

A `path` here is an absolute path on the machine of the compiler. The
compiler accepts it only in a folder that its operator allows. For the example,
start the compiler with that folder:

```bash
cloacinactl compiler start --allow-local-path /workspace/providers
```

By default, the compiler allows no folder. See
[Allow a local folder](../../service/running-the-compiler/#6-allow-a-local-folder).
The commands and the compiler refuse a relative path. A Python
package cannot carry a provider in its own folder: publish the provider, or use
a git dependency.

In the workflow module, add a member as you add a task. A task can then depend on `"reader"`:

```python
cloaca.constructor(
    id="reader",
    from_="cloacina-provider-fs@0.1.1",
    constructor="read_file",
    config={"path": "/etc/hostname"},
    grants={"fs": ["ro:/etc"]},
    runtime="wasm",  # Optional trust-tier pin.
)
```

`cloaca.constructor` takes `id`, `from_`, `constructor`, and the optional
`config`, `grants`, `dependencies` and `runtime`. The compiler makes a temporary
Cargo project from the declared specs, and builds each provider into the package.
If a `cloaca.constructor` names a provider that is not in
`[metadata.providers]`, the import of the module fails at load. The loader does
not look for the provider in the providers of another package.

## A trigger or a reactor from a provider

A provider member can run a poll trigger or decide when a reactor fires. In
Rust, put `#[trigger]` on a unit struct and name the member:

```rust
#[trigger(
    on = "load_orders",
    poll_interval = "30s",
    from = "cloacina-provider-sensor@0.1.0",
    constructor = "file_present",
    config = { path = "/data/in/ready" },
    grants = { fs = ["ro:/data/in"] },
)]
pub struct OrdersReady;
```

`#[reactor]` takes the same keys:

```rust
#[reactor(
    name = "gate",
    accumulators = [alpha, beta],
    criteria = when_any(alpha, beta),
    from = "cloacina-provider-quorum@0.1.0",
    constructor = "quorum",
    config = { required = 2 },
)]
pub struct Gate;
```

In Python, give the same keywords to the decorators. The decorated function or
class body has no effect on the firing:

```python
@cloaca.trigger(
    name="orders_ready",
    on="load_orders",
    poll_interval="30s",
    from_="cloacina-provider-sensor@0.1.0",
    constructor="file_present",
    config={"path": "/data/in/ready"},
    grants={"fs": ["ro:/data/in"]},
)
def orders_ready():
    pass
```

A member trigger needs `poll_interval`; `cron` with a member is an error. The
member must be of the correct kind: a trigger member for `#[trigger]`, a
reactor member for `#[reactor]`. Another kind makes the load fail, and the
error names the kind.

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

- The reconciler of the server and each agent unpack the providers of the
  package. They resolve each declared node **before** they build the workflow.
  If a package declares constructor nodes but carries no providers, the load
  fails. An agent gets the providers from the server, addressed by content.
- The node runs in a WebAssembly System Interface (WASI) sandbox. The `grants`
  of the workflow set what the sandbox can reach. With no grant, the sandbox
  reaches nothing. See
  [Capability Grants](../../../explanation/primitives/constructors/grants/).
- A path in `config` and in `grants` is a path on the agent that runs the node
  or polls the trigger. The files must be there: put them in the agent image, or
  mount the folder in each agent of the pool. A server with `--single-trust`
  uses its own file system.
- **The loader checks the trust tier before it loads anything.** The sandbox
  enforces `grants` on a WASM provider. On a native provider, `grants` are
  advisory only. Thus, if you declare `grants` and the provider resolves to
  native, the load fails. To accept this, set `runtime = "native"`.
- `runtime = "wasm"` or `runtime = "native"` on `constructor!(...)`,
  `cloaca.constructor(...)` or `#[reactor(...)]` pins the tier. If the resolved
  provider has a different tier, the load fails, and the error names both
  tiers.
## After a release that changes the plugin interface

A Rust package is a library that you build against one version of the Cloacina plugin interface. A minor release can change that version; its changelog then says so under "Upgrade notes". After the upgrade, the compiler builds each Rust package with the old interface again one time. It uses the kept source and the crates that the pins resolve to. The package stays in service during the build.

- If the new build has the new interface, the package runs. You do not need to publish it again.
- If the new build has the old interface again, the compiler marks the package as one that needs a new publish. Causes are `cloacina = "0.15"` in `Cargo.toml`, or an old `Cargo.lock`. The mark names both interfaces and the step to do.

A marked package stays in service. During a rolling upgrade, the agents of the old release still run it. When all live agents of its tenant and pool load another interface, its tasks fail at once, with no retry. The failure gives the reason and the step. If the pool has no live agent, a task waits.

Before the compiler looks at a package, the package has no mark. A task of such a package waits for the new build when no live agent loads the old interface. Its wait reason is `plugin_interface`.

To fix each marked package, do these steps:

1. Change the `cloacina` pin in its `Cargo.toml` to the new minor version.
2. Update `Cargo.lock`.
3. Publish the package again.

`cloacinactl package list --needs-new-build` lists the marked packages of the tenant. Add `--all-tenants` with a platform admin API key (`GET /v1/packages/needs-new-build`). The API gives `plugin_interface_version` and `needs_new_build` for each package.

### Packages with a native provider

A native provider is a library too. A package with a bundled native provider, in Rust or in Python, needs a release of the provider for the new minor. With an older release of the provider, the compiler refuses a new build of the package. The error names the provider.

The compiler does not build a Python package with an old native provider again. It marks the package, and the mark names the provider. To fix the package, do these steps:

1. Find the release of the provider for the new minor in the changelog of the provider.
2. If the version in `[metadata.providers]` or `Cargo.toml` does not include that release, change it.
3. For a Rust package, update `Cargo.lock`.
4. Publish the package again.

A later release of the provider does not start a build of a marked package. A person must publish it. This is also true for a version requirement that includes the new release, such as `"0.1"`.

A WASM provider needs no new release. A Python package with no native provider has no plugin interface.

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

For a Rust package, `[metadata.providers]` adds to the `constructor!` references in the source. Use it when the provider must not be in the Cargo graph of your crate, for example a native rdkafka provider. The compiler builds each declared provider for its own runtime (a WASM component or a native cdylib). The source of the accumulator sends its events directly into the boundary channel of the graph.

The loader binds the config values **by name** to the `#[config]` fields of the
member. An unknown key or a missing key makes the load fail, and the error names
the key. The loader fills a `{{ VAR }}` template from the `CLOACINA_VAR_<VAR>`
environment variable of the process that runs the accumulator. On a server
without single trust that is the worker of the reactor, so set the variable
in the environment of the tenant's agents. Native providers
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
| A stream accumulator on a native provider | Loads. The source runs in the worker of its reactor, on an agent of the tenant. |
| A trigger from a provider member (WASM or native) | Loads. The trigger polls on an agent of the tenant. |
| A reactor from a provider member (WASM or native) | Loads. The member runs in the worker of its reactor, on an agent of the tenant. |

The server opens no provider. With `--single-trust` and in embedded use,
providers load in the process itself.

A stream source that commits a position (the Kafka provider) commits only
what the host has stored:

- On an agent, that is what a checkpoint stored on the server covers.
- With `--single-trust` and in embedded use, that is what the stored state of the
  reactor in the database has.
- An embedded runner with no state store stores nothing. The source commits a
  message when the reactor takes it, and a stop of the process can lose it.

After a restart or a failover the source reads again from the last
commit, so delivery is at least once. A rebalance of the consumer group does the
same: the new owner of a partition reads each message with no commit.
Make the graph safe to run two times on one message.

A message whose run failed does not run again after a restart.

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

:::caution
`set_provider_search_path` is for embedded use and single-tenant use only. On a multi-tenant host, it makes the providers of one tenant visible to the constructor nodes of another tenant.
:::

A multi-tenant host gives each load its own scope. The `*_in` entry points of the loader take the directory as an argument. `ScopedProviderSearch` sets the directory for call sites that cannot take an argument, for example `cloaca.constructor(...)` in Python. A package with no providers gets a scope that skips level 2, so it cannot get the staged providers of another load.
