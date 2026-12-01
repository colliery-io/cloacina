---
title: "Reference"
description: "Lookup-style reference: APIs (Rust & Python), CLI, HTTP/WebSocket, configuration, metrics, SDKs, and the glossary."
sidebar:
  order: 40
---

Reference pages for each part of Cloacina, for embedded use and for the
service. They cover the Rust and Python APIs, the `cloacinactl` CLI, the HTTP
and WebSocket protocols, and the configuration and environment variables. They
also cover the metrics, the client SDKs, the glossary and troubleshooting.

**Who this is for:** a reader who needs one API, flag, endpoint or
configuration value. To learn a concept, read the explanation pages.

**Prerequisites:** none. For the concepts behind a symbol, start from
**[Start Here](../)** or **[Engine & Primitives](../explanation/engine/)**.

- [CLI Reference](cli/)
- [HTTP API Reference](http-api/)
- [Server Flags](server-flags/)
- [cloacinactl Flags](cloacinactl-flags/)
- [Agent Flags](agent-flags/)
- [Compiler Flags](compiler-flags/)
- [Configuration Reference](configuration/)
- [Macro Reference](macros/)
- [Error Reference](errors/)
- [Python Environment Variables](python-environment-variables/)
- [Repository Structure](repository-structure/)
- [Topology Dict Schema](topology-dict-schema/)
- [API Error Envelope](api-error-envelope/)
- [Metrics Catalog](metrics-catalog/)
- [Compatibility Promise](compatibility-promise/)
- [DatabaseAdmin API Reference](database-admin/)
- [Package Signing API Reference](package-signing-api/)
- [Environment Variables](environment-variables/)
- [cloacina-testing API Reference](testing-crate/)
- [package! Macro Reference](package-shell-macro/)
- [FFI Vtable Reference](ffi-vtable/)
- [Computation Graph Reference](computation-graphs/)
- [SDKs](sdks/)
  - [Rust SDK](sdks/rust/)
  - [Python SDK](sdks/python/)
  - [TypeScript SDK](sdks/typescript/)
- [WebSocket Protocol](websocket-protocol/)
- [API Reference](python-api/)
  - [Context](python-api/context/)
  - [DefaultRunner](python-api/runner/)
  - [WorkflowBuilder](python-api/workflow-builder/)
  - [Database Admin](python-api/database-admin/)
  - [Task Decorator](python-api/task/)
  - [Computation Graphs](python-api/computation-graphs/)
  - [Trigger Decorator](python-api/trigger/)
  - [Workflow](python-api/workflow/)
  - [Configuration](python-api/configuration/)
  - [WorkflowResult](python-api/pipeline-result/)
  - [Exceptions](python-api/exceptions/)
- [Package Manifest](package-manifest/)
- [Glossary](glossary/)
- [Troubleshooting](troubleshooting/)

## Generated API reference

[plissken](https://github.com/colliery-io/plissken) generates these pages
from the source, with `plissken.toml` at the repository root. They are the
reference for each symbol:

- [Rust API](api/): `cloacina`, `cloacina-workflow` and `cloacina-computation-graph`.
- [Python API (`cloaca`)](api/cloaca/): the PyO3 bindings.
