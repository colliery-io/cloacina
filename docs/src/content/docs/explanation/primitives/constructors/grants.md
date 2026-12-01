---
title: "Capability Grants"
description: "The default-closed grants grammar — what a constructor's sandbox may reach, decided by the consumer."
sidebar:
  order: 30
---

A constructor executes inside a WASI sandbox that can reach **nothing** by
default: no filesystem, no network, no environment. The **consumer**, not the
author, widens it per instance with `grants`. The same constructor code can
run wide open in one workflow and sealed in another.

The grammar is the same on every consumer surface: Rust `constructor!`,
Rust `#[reactor(constructor = ...)]` and Python `cloaca.constructor(...)`.

```rust
grants = {
    fs   = ["ro:/data", "rw:/scratch"],
    env  = ["API_REGION"],
    http = ["api.example.com", "*.internal:8443"],
    tcp  = ["db.internal:5432"],
}
```

## The five kinds

| Kind | Pattern | Effect |
| --- | --- | --- |
| `fs` | `ro:<path>` / `rw:<path>` | Pre-opens the directory read-only / read-write. Everything outside stays invisible. A bare path with no `ro:`/`rw:` prefix is a hard error: the load fails closed. |
| `env` | `<NAME>` | Passes the **host's** value of that variable through by name (skipped silently if unset). Literal values are not supported. |
| `http` | `<host>[:port][/path-glob]`, `*` globs | Grants the http capability plus a per-request egress policy matching host/port/path. |
| `tcp` | `<host>:<port>`, `*:<port>`, `*` | Grants raw sockets plus a per-connection policy. A DNS host is resolved once at load and matched by `(ip, port)`. |
| `secrets` | `<name>` | Allow-lists the named secrets the member may resolve through the secret store; anything not listed is denied (`NotGranted`, distinct from `NotFound`). |

## Semantics

- **Default-closed, fail-closed.** No grant means deny. A malformed grant
  aborts the load; it never widens access.
- **Symlinks cannot escape.** A path inside a granted tree that links outside
  it is refused (`Operation not permitted`). Grant the real target.
- **Denial surfaces at the operation**, not at load: an ungranted read fails
  inside the member (a task node fails, a trigger never fires) with the WASI
  error naming the path.
- **Load-time lint.** A capability the provider declares and the consumer did
  not grant is logged as a warning at load.

## Native providers bypass enforcement

Grant enforcement applies **only to WASM providers**. A provider packaged with
`runtime = native` runs **trusted and unsandboxed, in-process**: no WASI
sandbox, no capability allow-list, no egress policy
(`ProviderRuntime::grants_enforced()` returns true only for `Wasm`; the native
load path takes no grants). Treat a native provider like a normal Rust
dependency: review it, pin it and trust it, or use a WASM provider.
`cloacinactl constructor package --native` prints this trust tier.

### You cannot reach unenforced grants by accident

A provider can ship as WASM in one version and native in the next, which
would quietly make your `grants` decoration. Two rules prevent that:

- **`grants` against a provider that resolves native is a load error**, unless
  you acknowledge the tier. The message names the three ways out:

  > grants are not enforced on native providers; either pin `runtime = "wasm"`,
  > acknowledge with `runtime = "native"`, or remove grants

- **You can pin the tier** with an optional `runtime` on the consumption site.
  If the resolved provider disagrees, the load fails and names both runtimes:

  ```rust
  constructor!(
      id = "read_config",
      from = "cloacina-provider-fs@0.1",
      constructor = "read_file",
      config = { path = "/etc/app.toml" },
      grants = { fs = ["ro:/etc"] },
      runtime = "wasm",          // fail the load if this provider ever goes native
  );
  ```

  `#[reactor(.., runtime = "..")]` takes the same pin. With
  `runtime = "native"` the node loads, the grants stay advisory, and the
  loader logs a warning.
