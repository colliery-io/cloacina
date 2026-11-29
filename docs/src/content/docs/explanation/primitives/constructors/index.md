---
title: "Constructors & Providers"
description: "Reusable, WASM-sandboxed, parameterized factories that produce configured Cloacina primitives."
sidebar:
  order: 45
---

A **constructor** is a reusable, parameterized factory for one of Cloacina's
primitives (task, trigger, accumulator, reactor). You author it once — a struct
plus a body — and consumers instantiate it with their own configuration and
capability grants. Constructors run **WASM-sandboxed**, so a consumer decides
exactly what the sandbox may reach (files, network, environment) via
default-closed `grants`.

A **provider** is a *suite* of constructors: one crate compiles to one WASM
component that may expose **N members**, indexed by a `provider.json`. A consumer
selects a member with `constructor = "<name>"` and references the provider with
`from = "<provider crate>"`.

(A second, opt-in **native** tier exists for providers that must wrap C
libraries — those run trusted and unsandboxed, and grants are *not* enforced
for them. See [Capability Grants](grants/) and the trust-tier
table in [Author a Constructor Provider](../../../how-to/constructors/author-a-provider/).)

## How it flows

Providers ride Cargo's dependency model — there is no separate provider registry
to operate:

1. **Author** a provider crate (`cloacina-provider-<name>`) with one or more
   `#[constructor]` members and one `constructor_provider!` declaration.
2. **Consume** it from a workflow: add the crate as an ordinary Cargo dependency
   (Rust) or declare it in `[metadata.providers]` (Python), then reference a
   member with `constructor!(from = "...", constructor = "...")` /
   `cloaca.constructor(...)`.
3. **Build**: the compiler discovers the reference, resolves the provider from
   the dependency graph, builds it to a `wasm32-wasip2` component, and **packs
   it into the workflow package** — the deployed artifact is hermetic.
4. **Run**: the server (or an agent — fleet dispatch is transparent)
   unpacks the packed provider at load, resolves the member, binds the
   consumer's config, and executes it inside a WASI sandbox scoped exactly to
   the consumer's grants.

Two providers are published to crates.io from `providers/`:
`cloacina-provider-fs` (a WASM task suite, `read_file` and `write_file`) and
`cloacina-provider-kafka` (a native stream-accumulator suite). Reference
providers for the other kinds (a trigger, `cloacina-provider-sensor`; an
accumulator, `cloacina-provider-extract`; a reactor, `cloacina-provider-quorum`)
are in `examples/constructor-contract/`.

- [Author a Constructor Provider](../../../how-to/constructors/author-a-provider/)
- [Consume a Constructor Provider](../../../how-to/constructors/consume-a-provider/)
- [Capability Grants](grants/)
