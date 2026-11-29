---
title: "Variable Registry"
description: "How to use the CLOACINA_VAR_ environment variable system for external configuration"
sidebar:
  order: 60
  label: "Variable Registry (var/var_or)"
---

The variable registry reads configuration values from `CLOACINA_VAR_` environment variables at runtime. Thus you keep secrets and settings for each environment out of the workflow code.

## Prerequisites

- A workflow in Rust or Python

## Convention

Each variable has the `CLOACINA_VAR_` prefix:

```bash
export CLOACINA_VAR_KAFKA_BROKER=localhost:9092
export CLOACINA_VAR_ANALYTICS_DB=postgres://user:pass@host/db
export CLOACINA_VAR_API_KEY=abc123
export CLOACINA_VAR_MODEL_THRESHOLD=0.85
```

In your code, use the name **without** the prefix.

## Rust API

### Required Variable

```rust
use cloacina::var;

// Reads CLOACINA_VAR_KAFKA_BROKER
let broker = var("KAFKA_BROKER")?;
// Returns Err(VarNotFound) if not set
```

### Optional Variable with Default

```rust
use cloacina::var_or;

// Reads CLOACINA_VAR_MODEL_THRESHOLD, falls back to "0.5"
let threshold: f64 = var_or("MODEL_THRESHOLD", "0.5").parse().unwrap();
```

### Template Resolution

`resolve_template` replaces each `{{ VAR_NAME }}` placeholder in a string with the value of the variable:

```rust
use cloacina::var::resolve_template;

// With CLOACINA_VAR_HOST=db.example.com and CLOACINA_VAR_PORT=5432
let url = resolve_template("postgres://user@{{ HOST }}:{{ PORT }}/mydb")?;
// Result: "postgres://user@db.example.com:5432/mydb"
```

If a variable is missing, `resolve_template` returns `Err(Vec<VarNotFound>)` with each missing name. A `{{` without a closing `}}` stays in the output unchanged, and it is not an error.

Spaces inside `{{ }}` have no effect: `{{  HOST  }}` gives the same value as `{{ HOST }}`. There is no escape syntax. Each `{{ ... }}` pair is a variable reference.

## Python API

### Required Variable

```python
import cloaca

# Reads CLOACINA_VAR_KAFKA_BROKER
broker = cloaca.var("KAFKA_BROKER")
# Raises KeyError if not set
```

### Optional Variable with Default

```python
# Reads CLOACINA_VAR_MODEL_THRESHOLD, falls back to "0.5"
threshold = float(cloaca.var_or("MODEL_THRESHOLD", "0.5"))
```

The Python API has no template function.

## Use Cases

### Database Connections for Each Environment

```python
@cloaca.task()
def load_data(context):
    db_url = cloaca.var("WAREHOUSE_URL")
    # dev:  CLOACINA_VAR_WAREHOUSE_URL=sqlite:///tmp/dev.db
    # prod: CLOACINA_VAR_WAREHOUSE_URL=postgres://prod-host/warehouse
    conn = connect(db_url)
    conn.execute(...)
    return context
```

### Credentials for Each Tenant

```python
@cloaca.task()
def call_api(context):
    api_key = cloaca.var("PARTNER_API_KEY")
    # Each tenant's daemon sets a different key
    response = requests.get(url, headers={"X-API-Key": api_key})
    context.set("response", response.json())
    return context
```

### Configuration Thresholds

```rust
use cloacina::{task, var_or, Context, TaskError};

#[task(id = "evaluate_model")]
async fn evaluate(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
    let threshold: f64 = var_or("CONFIDENCE_THRESHOLD", "0.8")
        .parse()
        .map_err(|e| TaskError::ExecutionFailed {
            message: format!("bad threshold: {e}"),
            task_id: "evaluate_model".into(),
            timestamp: chrono::Utc::now(),
        })?;

    let score = context.get("score").unwrap().as_f64().unwrap();
    context.insert("passed", serde_json::json!(score >= threshold))?;
    Ok(())
}
```

### Templates in Accumulator Configuration

A provider stream accumulator in a packaged computation graph can use `{{ VAR_NAME }}` in its config values. When the runner loads the accumulator, it calls `resolve_template()` on each config value. The runner reads the environment variables of the host process. If a variable is missing, the accumulator does not start, and the runner logs an error.

## Error Handling

### Rust

`var()` returns `Result<String, VarNotFound>`. The error message gives the name of the environment variable:

```
required variable 'KAFKA_BROKER' not set (expected env var CLOACINA_VAR_KAFKA_BROKER)
```

### Python

`cloaca.var()` raises `KeyError` with the same message:

```
KeyError: "required variable 'KAFKA_BROKER' not set (expected env var CLOACINA_VAR_KAFKA_BROKER)"
```

If the value is optional, use `cloaca.var_or()`.

## See Also

- [Environment Variables Reference](../../../reference/environment-variables/) — all Cloacina environment variables
- [Per-Tenant Credentials Tutorial](../../../tutorials/embed/06-multi-tenancy/) — tenant-scoped configuration
- [Packaging Python Workflows](../packaging-python-workflows/) — using variables in packaged workflows
