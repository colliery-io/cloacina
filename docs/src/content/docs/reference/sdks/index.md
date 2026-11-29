---
title: "Service SDKs"
description: "Service-client SDKs for cloacina-server — Rust, Python, and TypeScript"
sidebar:
  order: 35
  label: "SDKs"
---

Run the server as a managed service and call it from your backend, your scripts, or your UI. Three first-party software development kits (SDKs) use the [OpenAPI contract](../../openapi.json) of the server. Each SDK has the same version as the server:

| SDK | Package | Install |
|---|---|---|
| [Rust](rust/) | `cloacina-client` on crates.io | `cargo add cloacina-client` |
| [Python](python/) | `cloacina-client` on PyPI | `pip install cloacina-client` |
| [TypeScript](typescript/) | `@cloacina/client`, in the repository (`clients/typescript`), not on npm | [build from the repository](typescript/) |

**Version lockstep:** SDK `X.Y.Z` comes from the contract of `cloacina-server X.Y.Z`. The project tests it against that server version only, and supports it on that version only. The SDKs have no separate release schedule.

**Two modes of use.** These SDKs are *service clients*: they talk to a running server over HTTP and WebSocket. To run the workflow engine in your own process, use the `cloacina` Rust crate or the `cloaca` Python package.

## Shared concepts

- **Authentication:** each request sends an API key as `Authorization: Bearer <key>`. The key and the URL path set the tenant. A WebSocket connection never sends the API key. For each connection, the SDK gets a single-use ticket that is valid for 60 seconds (`POST /v1/auth/ws-ticket`).
- **Errors** use one envelope: `{"error": "<human message>", "code": "<machine code>"}`. Each SDK gives both fields on its typed error.
- **Lists** come in `{items, total}` envelopes. The Python and TypeScript SDKs have an iterator that reads all pages of executions.
- **Live events** come over the [delivery WebSocket](../websocket-protocol/) with at-least-once delivery. The wrapper of each SDK removes duplicates, sends acks, and reconnects.
- **The contract has checks:** the nightly CI run calls each endpoint and each WebSocket lifecycle on a live server (`angreal test sdk-contract`). On each pull request, CI compares the committed TypeScript types with a fresh generation from the committed spec.
