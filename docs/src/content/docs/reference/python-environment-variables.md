---
title: "Python Environment Variables"
description: "Environment variables that the Python `cloaca` module and the Python package loader read."
sidebar:
  order: 10
---

This page lists the environment variables that affect Python workflows. For the variables of the server, the compiler, the agent and the daemon, see [Environment Variables](../environment-variables/).

## No `CLOACA_*` prefix

Cloacina has no `CLOACA_*` environment variables. The Python module reads some of the `CLOACINA_*` variables of the Rust engine.

## The variables

| Variable | Read by | Default | Description |
|---|---|---|---|
| `CLOACINA_VAR_<NAME>` | `cloaca.var()`, `cloaca.var_or()` | None | A value that a workflow reads at runtime. See [Registry variables](#registry-variables-cloacina_var_). |
| `RUST_LOG` | The runner thread of `cloaca.DefaultRunner` | `info` | The log filter of the runner thread. It uses the `EnvFilter` syntax of `tracing-subscriber`. |
| `CLOACINA_PROVIDER_PATH` | `cloaca.constructor(...)` | `./providers` | The folder of unpacked provider packages. Python uses the same search path as Rust. See [Constructor providers](../environment-variables/#constructor-providers). |
| `CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS` | The Python package loader | `60` | Seconds that the loader waits for the import of the module of a Python package. After this time, the loader stops the import and the load fails. A value that is not a positive whole number gives a warning in the log, and the loader uses `60`. |

These processes load Python packages: the server with single trust, the agent, and the describe step of the compiler.

## Registry variables (`CLOACINA_VAR_*`)

The variable registry reads named connections, secrets and settings from `CLOACINA_VAR_<NAME>` environment variables at runtime. From Python:

```python
import cloaca

broker = cloaca.var("KAFKA_BROKER")              # reads CLOACINA_VAR_KAFKA_BROKER; raises KeyError if unset
threshold = cloaca.var_or("MODEL_THRESHOLD", "0.5")  # reads CLOACINA_VAR_MODEL_THRESHOLD, else "0.5"
```

```bash
export CLOACINA_VAR_KAFKA_BROKER=localhost:9092
export CLOACINA_VAR_MODEL_THRESHOLD=0.85
```

See the [Variable Registry how-to](../../how-to/embed/variable-registry/) for more.

## See also

- [Environment Variables](../environment-variables/).
- [Python · API Reference · Configuration](../python-api/configuration/).
