---
title: "Variable Registry"
description: "How to use the CLOACINA_VAR_ environment variable system for external configuration"
sidebar:
  order: 60
  label: "Variable Registry (var/var_or)"
---

The variable registry reads configuration values from `CLOACINA_VAR_` environment variables at runtime. Thus you keep secrets and settings for each environment out of the workflow code.

Set each variable with the `CLOACINA_VAR_` prefix, for example `export CLOACINA_VAR_KAFKA_BROKER=localhost:9092`. In your code, use the name **without** the prefix.

## Rust

```rust
use cloacina::{var, var_or};

let broker = var("KAFKA_BROKER")?;                     // reads CLOACINA_VAR_KAFKA_BROKER
let threshold: f64 = var_or("MODEL_THRESHOLD", "0.5").parse().unwrap();
```

`var()` returns `Result<String, VarNotFound>`. The error message gives the name of the environment variable:

```
required variable 'KAFKA_BROKER' not set (expected env var CLOACINA_VAR_KAFKA_BROKER)
```

`resolve_template` replaces each `{{ VAR_NAME }}` placeholder in a string with the value of the variable:

```rust
use cloacina::var::resolve_template;

// With CLOACINA_VAR_HOST=db.example.com and CLOACINA_VAR_PORT=5432
let url = resolve_template("postgres://user@{{ HOST }}:{{ PORT }}/mydb")?;
// "postgres://user@db.example.com:5432/mydb"
```

If a variable is missing, `resolve_template` returns `Err(Vec<VarNotFound>)` with each missing name. A `{{` without a closing `}}` stays in the output unchanged, and it is not an error. Spaces inside `{{ }}` have no effect. There is no escape syntax: each `{{ ... }}` pair is a variable reference.

## Python

```python
broker = cloaca.var("KAFKA_BROKER")                        # KeyError if not set
threshold = float(cloaca.var_or("MODEL_THRESHOLD", "0.5"))
```

`cloaca.var()` raises `KeyError` with the same message as Rust. The Python API has no template function.

## Templates in accumulator configuration

A provider stream accumulator in a packaged computation graph can use `{{ VAR_NAME }}` in its config values. When the runner loads the accumulator, it calls `resolve_template()` on each config value, with the environment variables of the host process. If a variable is missing, the accumulator does not start, and the runner logs an error.
