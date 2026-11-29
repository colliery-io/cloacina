---
title: "Use Secrets in a Workflow"
description: "Declare the secrets a workflow needs, read them from a task through the resolution accessor, and bind them per instance with a $secret reference."
sidebar:
  order: 20
---

A [secret](../../../explanation/service/secrets/) is the encrypted sibling
of a parameter: a named bundle of named fields a workflow references **by name**
rather than carrying in the clear. This guide covers the three authoring steps —
declaring the secrets a workflow requires, reading their values inside a task,
and binding a concrete secret to an instance.

For creating and rotating the secrets themselves, see
[Manage Secrets](../../service/manage-secrets/).

## Declare required secrets

Declare the secrets a workflow needs next to its params. Declared secrets ride
in the packaged manifest as encrypted, required input slots, so the runtime
knows which secrets a workflow expects — but their values are delivered through
a separate channel, never as params.

On `cloacina-server` the declaration is required to read a secret: a task
reads only the secrets its package declares. A name the package does not
declare is refused with `secret not granted`, also when a stored secret of
that name exists in the tenant. A package that declares no secret reads none.

**Rust** — add a `secrets(...)` list to `#[workflow(...)]`:

```rust
#[workflow(
    name = "reach_out",
    params(region: String = "us-east-1".to_string()),
    secrets(db_prod, stripe_key)
)]
pub mod reach_out {
    use super::*;

    #[task(id = "call_api", dependencies = [])]
    pub async fn call_api(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        // ... read secrets here (see below)
        Ok(())
    }
}
```

A declared secret name may not collide with a declared param name, and duplicate
secret names are rejected at compile time.

**Python** — apply `@cloaca.workflow_secrets(...)`, stacked above a
`@cloaca.task` function in the workflow's packaged source (the same placement
convention as `@cloaca.workflow_params`; there is no `@cloaca.workflow`
decorator):

```python
@cloaca.workflow_secrets("db_prod", "stripe_key")
@cloaca.task(id="call_api")
def call_api(context):
    ...
```

The compiler parses the decorator from source at build time into the same
encrypted manifest slots as the Rust form; at runtime it is a no-op
pass-through, so importing a package that uses it never fails.

## Read a secret from a task

Task bodies read resolved secrets through the `Context` secret accessor. The
returned map is handed to the task and is **never** written into the context's
serialized data, so it cannot reach `schedules.params`, the fires log, or
execution history.

```rust
// Whole secret: a { field: value } map.
let db = context.secret("db_prod").await?;
let host = &db["host"];

// A single field directly.
let password = context.secret_field("db_prod", "password").await?;
```

**Python** — the `cloaca` `Context` exposes the same two accessors. They call
through to the same resolver, so reads have full parity with Rust (including
`$secret` alias-awareness):

```python
@cloaca.task(id="call_api")
def call_api(context):
    # Whole secret: a { field: value } dict.
    db = context.secret("db_prod")
    host = db["host"]

    # A single field directly.
    password = context.secret_field("db_prod", "password")
```

The resolved value is returned to the task only; like the Rust accessor, it is
never written into the context's serialized data.

`secret(...)` errors clearly when no resolver is configured on the deployment
(`CLOACINA_SECRET_KEK` unset), when the name is not found or not granted, and
`secret_field(...)` when the secret exists but lacks the requested field. In
Python these surface as `RuntimeError` (not configured / backend error),
`KeyError` (secret or field not found), and `PermissionError` (name not granted).

On `cloacina-server`, a task may read, for each name its package declares, the
stored secret the run binds to that name, or the stored secret of that name
when the run binds none. Any other name is not granted:

```text
secret not granted: b_secret: package `orders` does not declare it; a task reads only the secrets its package declares (`secrets(...)` in `#[workflow]`, `@cloaca.workflow_secrets(...)` in Python)
```

On the fleet, the server refuses the dispatch of a task whose context binds a
secret its package does not declare, and the agent refuses any name the work
packet does not carry. Each refusal by the server writes an audit row with the
action `secret.refused`.

On the embedded / in-process path, the host wires the resolver into the runner —
for example from `CLOACINA_SECRET_KEK`:

```rust
use cloacina::security::{SecretStore, SecretStoreResolver};

let store = SecretStore::new(dal);
if let Some(resolver) = SecretStoreResolver::from_env(store, org_id)? {
    runner_builder = runner_builder.secret_resolver(resolver.into_arc());
}
```

On the service path, the server attaches the resolver for you (directly for
in-process execution, or via the per-execution envelope wrap for the
[fleet](../../../explanation/service/execution-agent-fleet/)).

## Bind a secret to an instance

A [workflow instance](../../../explanation/primitives/scheduling/workflow-instances/) binds
values to a workflow's declared surface. To bind a **secret** instead of a plain
value, use a `$secret` **reference** in place of the value:

```json
{
  "region": "eu-west-1",
  "dst_credentials": { "$secret": "s3_prod" }
}
```

`region` is an ordinary param; `dst_credentials` is a *reference* to the secret
named `s3_prod`. At fire time the reference is routed away from the plaintext
param map into a separate name-to-name alias map (which carries no values), so
the task can read it by its declared binding name:

```rust
// Resolves the mapped secret `s3_prod` behind the local binding `dst_credentials`.
let creds = context.secret("dst_credentials").await?;
```

Every task of the run gets the bindings of the run's first context. A task's
output does not change them, and a task that runs after a failed one, or after
one that returned a new context, still has them.

A `$secret` value must be exactly `{"$secret": "<name>"}` (a single key mapping
to a non-empty string); anything else is rejected as malformed.

The same reference goes in the context of a direct run
(`POST /v1/tenants/{tenant_id}/workflows/{name}/execute`): a workflow that
declares a secret runs only when the context holds a reference for it.

```json
{ "context": { "dst_credentials": { "$secret": "s3_prod" } } }
```

A declared secret with no reference is refused with `400`
`workflow_input_invalid`. The message names the secret and shows the reference
to add:

```text
invalid execution context: secret 'dst_credentials' is declared by the workflow but not bound: add a reference for it, {"dst_credentials": {"$secret": "<name of a stored secret>"}}
```

Creating an instance without the reference is refused with the same message.

A reference for a name the package does not declare is refused with `400`
`secret_not_declared`, by the execute route and by the instance route. No run
and no instance is made. The message names the binding and the package, and
shows how to declare it:

```text
secret binding `lake`: package `orders` v1.2.0 does not declare it; a run binds only the secrets its package declares (`secrets(lake)` in `#[workflow]`, `@cloaca.workflow_secrets("lake")` in Python)
```

The routes read the declaration of the package's active version, from its
stored metadata document. A package with no stored document, or with no built
version, has no declaration: each reference is refused. An instance is checked
when it is created; each fire runs on the version active at that time.

A task that asks for a name that no stored secret and no reference matches gets
`secret not found: <name>`, followed by the same reference form. This composes
with the rest of the instance model — rotating `s3_prod` takes effect on the
next fire with no change to the instance or the workflow, because the binding
names the secret rather than embedding its value.

## See also

- [Secrets](../../../explanation/service/secrets/) — the security model:
  encryption at rest, the no-leak guarantee, and fleet delivery.
- [Manage Secrets](../../service/manage-secrets/) — create,
  rotate, list, and delete secrets.
- [Workflow Instances](../../../explanation/primitives/scheduling/workflow-instances/) — the
  instance model `$secret` references compose with.
