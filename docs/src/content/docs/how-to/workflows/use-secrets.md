---
title: "Use Secrets in a Workflow"
description: "Declare the secrets a workflow needs, read them from a task through the secret accessor, and bind them per instance with a $secret reference."
sidebar:
  order: 20
---

A [secret](../../../explanation/service/secrets/) is an encrypted set of named
fields. A workflow refers to a secret **by name** and does not carry its value.
This guide shows three things:

1. Declare the secrets that a workflow needs.
2. Read the values of a secret in a task.
3. Bind a stored secret to an instance or an execution.

To create, rotate or delete the secrets, see
[Manage Secrets](../../service/manage-secrets/).

## Declare required secrets

Declare the secrets of a workflow next to its params. The package manifest
holds each declared secret as an encrypted, required input slot. The runtime
thus knows which secrets a workflow expects. The values do not go in the
params: the runtime delivers them through a separate channel.

On `cloacina-server`, a task reads only the secrets that its package declares.
The server refuses a name that the package does not declare with
`secret not granted`, also when the tenant holds a stored secret of that name.
A package that declares no secret reads no secret.

**Rust**: add a `secrets(...)` list to `#[workflow(...)]`.

```rust
use cloacina_workflow::{Context, TaskError, task, workflow};

#[workflow(
    name = "reach_out",
    params(region: String = "us-east-1".to_string()),
    secrets(db_prod, stripe_key)
)]
pub mod reach_out {
    use super::*;

    #[task(id = "call_api", dependencies = [])]
    pub async fn call_api(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        // Read the secrets here (see below).
        Ok(())
    }
}
```

The macro gives a compile error in these cases:

- A secret name is the same as a declared param name.
- A secret name occurs two times in the list.

**Python**: put `@cloaca.workflow_secrets(...)` above a `@cloaca.task`
function in the packaged source of the workflow. Use the same position as for
`@cloaca.workflow_params`. Python has no `@cloaca.workflow` decorator.

```python
@cloaca.workflow_secrets("db_prod", "stripe_key")
@cloaca.task(id="call_api")
def call_api(context):
    ...
```

The compiler reads the decorator from the source when it builds the package.
It writes the same encrypted manifest slots as the Rust form. At run time, the
decorator does nothing and gives back the function. Thus an import of the
package does not fail because of it.

## Read a secret from a task

A task reads a secret through the secret accessors of `Context`. The accessor
gives the value to the task only. It does not write the value into the
serialized data of the context. Thus the value cannot get into
`schedules.params`, the fires log or the execution history.

The Rust accessors return `SecretAccessError`. `TaskError` has no conversion
from it, so map the error yourself:

```rust
// The full secret: a { field: value } map.
let db = context.secret("db_prod").await.map_err(|e| TaskError::Unknown {
    task_id: "call_api".to_string(),
    message: format!("secret resolution failed: {e}"),
})?;
let host = &db["host"];

// One field.
let password = context
    .secret_field("db_prod", "password")
    .await
    .map_err(|e| TaskError::Unknown {
        task_id: "call_api".to_string(),
        message: format!("secret resolution failed: {e}"),
    })?;
```

**Python**: the `cloaca` `Context` has the same two accessors. They call the
same resolver as Rust, and they also follow `$secret` references:

```python
@cloaca.task(id="call_api")
def call_api(context):
    # The full secret: a { field: value } dict.
    db = context.secret("db_prod")
    host = db["host"]

    # One field.
    password = context.secret_field("db_prod", "password")
```

The accessors return an error in these cases:

| Case | Rust `SecretAccessError` | Python exception |
|---|---|---|
| The deployment has no resolver (for example, `CLOACINA_SECRET_KEK` is not set) | `NotConfigured` | `RuntimeError` |
| The backend fails | `Backend` | `RuntimeError` |
| No secret has the name | `NotFound` | `KeyError` |
| The secret has no field of that name (`secret_field` only) | `FieldNotFound` | `KeyError` |
| The scope does not grant the name | `NotGranted` | `PermissionError` |

On `cloacina-server`, a task can read a secret for each name that its package
declares. If the execution binds a stored secret to the name, the task reads
that secret. If the execution binds none, the task reads the stored secret of
that name. Each other name is not granted:

```text
secret not granted: b_secret: package `orders` does not declare it; a task reads only the secrets its package declares (`secrets(...)` in `#[workflow]`, `@cloaca.workflow_secrets(...)` in Python)
```

On the agent fleet, the server refuses to dispatch a task if its context binds
an undeclared secret. The agent refuses each name that the work packet does not
carry. For each refusal, the server writes an audit row with the action
`secret.refused`.

On the embedded path, the host gives the resolver to the runner. This example
reads the key from `CLOACINA_SECRET_KEK`:

```rust
use cloacina::security::{SecretStore, SecretStoreResolver};

let store = SecretStore::new(dal);
if let Some(resolver) = SecretStoreResolver::from_env(store, org_id)? {
    runner_builder = runner_builder.secret_resolver(resolver.into_arc());
}
```

`SecretStoreResolver::from_env` returns `Ok(None)` when `CLOACINA_SECRET_KEK`
is not set. It returns an error when the value is not a 32-byte key in base64
or hex.

On the service path, the server attaches the resolver. It attaches it directly
for in-process execution. For the
[agent fleet](../../../explanation/service/execution-agent-fleet/), it puts the
secrets in the encrypted envelope of each execution.

## Bind a secret to an instance

A [workflow instance](../../../explanation/primitives/scheduling/workflow-instances/)
binds values to the declared params of a workflow. To bind a **secret**, put a
`$secret` **reference** in place of the value:

```json
{
  "region": "eu-west-1",
  "dst_credentials": { "$secret": "s3_prod" }
}
```

`region` is a plain param. `dst_credentials` is a reference to the secret
`s3_prod`. When the trigger fires, the runtime does not put the reference in
the plain param map. It puts it in a separate alias map, which holds names only.
The task then reads the secret by its declared binding name:

```rust
// Reads the secret `s3_prod` through the local binding `dst_credentials`.
let creds = context.secret("dst_credentials").await.map_err(|e| TaskError::Unknown {
    task_id: "copy".to_string(),
    message: format!("secret resolution failed: {e}"),
})?;
```

Each task of the execution gets the bindings of the first context of the
execution. The output of a task does not change them. A task that runs after
a failed task also has them. A task that runs after a task that returned a
new context also has them.

A `$secret` value must be exactly `{"$secret": "<name>"}`: one key with a
string value that is not empty. The runtime refuses each other form as a
malformed secret reference.

Use the same reference in the context of a direct execution
(`POST /v1/tenants/{tenant_id}/workflows/{name}/execute`). A workflow that
declares a secret runs only when the context holds a reference for it.

```json
{ "context": { "dst_credentials": { "$secret": "s3_prod" } } }
```

If the context has no reference for a declared secret, the server returns
`400` `workflow_input_invalid`. The message names the secret and shows the
reference to add:

```text
invalid execution context: secret 'dst_credentials' is declared by the workflow but not bound: add a reference for it, {"dst_credentials": {"$secret": "<name of a stored secret>"}}
```

The server returns the same message when you create an instance without the
reference.

If a reference names a binding that the package does not declare, the server
returns `400` `secret_not_declared`. The execute route and the instance route
both do this check. The server makes no execution and no instance. The message
names the binding and the package, and shows how to declare it:

```text
secret binding `lake`: package `orders` v1.2.0 does not declare it; a run binds only the secrets its package declares (`secrets(lake)` in `#[workflow]`, `@cloaca.workflow_secrets("lake")` in Python)
```

The routes read the declaration from the stored metadata document of the active
version of the package. A package with no stored document, or with no built
version, has no declaration. The routes then refuse each reference. The server
checks an instance when you create it. Each fire runs on the version that is
active at that time.

If no stored secret and no reference match the name that a task asks for, the
task gets `secret not found: <name>`. The same reference form follows the
message.

A binding names a secret and does not hold its value. Thus, when you rotate
`s3_prod`, the next fire uses the new value. The instance and the workflow do
not change.

## See also

- [Secrets](../../../explanation/service/secrets/): the security model, with
  encryption at rest, the no-leak guarantee and fleet delivery.
- [Manage Secrets](../../service/manage-secrets/): create, rotate, list and
  delete secrets.
- [Workflow Instances](../../../explanation/primitives/scheduling/workflow-instances/):
  the instance model that `$secret` references work with.
