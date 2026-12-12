---
title: "Use Secrets in a Workflow"
description: "Declare the secrets a workflow needs, read them from a task through the secret accessor, and bind them per instance with a $secret reference."
sidebar:
  order: 20
---

A [secret](../../../explanation/service/secrets/) is an encrypted set of named
fields. A workflow refers to a secret **by name** and does not carry its value.
To create, rotate or delete the secrets, see [Manage Secrets](../../service/manage-secrets/).

## Declare required secrets

Declare the secrets of a workflow next to its params. The package manifest
holds each declared secret as an encrypted, required input slot. The runtime
delivers the values through a separate channel, not in the params.

On `cloacina-server`, a task reads only the secrets that its package declares,
also when the tenant holds a stored secret of another name. A package that
declares no secret reads no secret.

**Rust**: add a `secrets(...)` list to `#[workflow(...)]`.

```rust
#[workflow(
    name = "reach_out",
    params(region: String = "us-east-1".to_string()),
    secrets(db_prod, stripe_key)
)]
pub mod reach_out { /* tasks */ }
```

The macro gives a compile error if a secret name is the same as a param name, or occurs two times in the list.

**Python**: put `@cloaca.workflow_secrets(...)` above a `@cloaca.task`
function in the packaged source of the workflow. Use the same position as for
`@cloaca.workflow_params`. Python has no `@cloaca.workflow` decorator.

```python
@cloaca.workflow_secrets("db_prod", "stripe_key")
@cloaca.task(id="call_api")
def call_api(context):
    ...
```

The compiler reads the decorator from the source and writes the same manifest
slots as the Rust form. At run time, the decorator does nothing.

## Read a secret from a task

A task reads a secret through the secret accessors of `Context`. The accessor
gives the value to the task only. It does not write the value into the
serialized data of the context. Thus the value cannot get into
`schedules.params`, the fires log or the execution history.

The Rust accessors return `SecretAccessError`. `TaskError` has no conversion
from it, so map the error yourself:

```rust
let map_err = |e: cloacina_workflow::SecretAccessError| TaskError::Unknown {
    task_id: "call_api".to_string(),
    message: format!("secret resolution failed: {e}"),
};
let db = context.secret("db_prod").await.map_err(map_err)?;          // { field: value }
let password = context.secret_field("db_prod", "password").await.map_err(map_err)?;
```

**Python**: the `cloaca` `Context` has the same two accessors, `context.secret("db_prod")` (a dict) and `context.secret_field("db_prod", "password")`. They call the same resolver as Rust, and they also follow `$secret` references.

The accessors return an error in these cases:

| Case | Rust `SecretAccessError` | Python exception |
|---|---|---|
| The deployment has no resolver (for example, `CLOACINA_SECRET_KEK` is not set) | `NotConfigured` | `RuntimeError` |
| The backend fails | `Backend` | `RuntimeError` |
| No secret has the name | `NotFound` | `KeyError` |
| The secret has no field of that name (`secret_field` only) | `FieldNotFound` | `KeyError` |
| The scope does not grant the name | `NotGranted` | `PermissionError` |

On `cloacina-server`, a stored secret with no `CLOACINA_SECRET_KEK` gives
`Backend` with a message that names the key. A task can read a secret for
each name that its package declares. If the execution binds a stored secret to the name, the task reads
that secret. If the execution binds none, the task reads the stored secret of
that name. For each other name, the task gets `secret not granted`.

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
has no value. It returns an error when the value is not a 32-byte key in base64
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
`s3_prod`. When the trigger fires, the runtime puts the reference in a separate
alias map, which holds names only. The task reads the secret by its binding name:

```rust
// Reads the secret `s3_prod` through the local binding `dst_credentials`.
let creds = context.secret("dst_credentials").await.map_err(map_err)?;
```

Each task of the execution gets the bindings of the first context of the
execution, whatever the tasks before it returned or did.

A `$secret` value must be exactly `{"$secret": "<name>"}`: one key with a
string value that is not empty. The runtime refuses each other form as a
malformed secret reference.

Use the same reference in the context of a direct execution
(`POST /v1/tenants/{tenant_id}/workflows/{name}/execute`). A workflow that
declares a secret runs only when the context holds a reference for it.

```json
{ "context": { "dst_credentials": { "$secret": "s3_prod" } } }
```

The execute route and the instance route both check the references, and make no execution and no instance on an error:

- If the context has no reference for a declared secret, the server returns `400` `workflow_input_invalid`. The message names the secret and shows the reference to add, for example `invalid execution context: secret 'dst_credentials' is declared by the workflow but not bound: add a reference for it, {"dst_credentials": {"$secret": "<name of a stored secret>"}}`.
- If a reference names a binding that the package does not declare, the server returns `400` `secret_not_declared`. The message names the binding and the package, and shows how to declare it.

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


## Workflow secrets of the tenants file

A **workflow secret** is an entry of a tenant in the
[tenants file](../../service/declare-tenants-in-git/). It has a name, a
Kubernetes Secret in the tenant namespace, and the packages whose tasks get
it. It holds no value, and no API route writes it. For its fields, see the
[Tenants File reference](../../../reference/tenants-file/#workflow-secret).

```yaml
tenants:
  - name: payments
    workflow_secrets:
      - name: orders-db
        secret: orders-db-prod
        packages: [orders_etl]
```

The package declares `orders-db` and the run binds it as for a stored secret
(`{"orders-db": {"$secret": "orders-db"}}`). The task reads it with
`context.secret("orders-db")`.

- The Kubernetes actuator mounts the Secret in every pool of the tenant,
  read-only, with mode `0440`, at `/var/run/cloacina/workflow-secrets/<name>/`.
  A pool whose Secret is missing shows it in its `problems`.
- At dispatch, the server checks the package of the task against
  `packages`. The server refuses a package outside the list, with the audit
  row `secret.refused`. A run binding to a workflow secret gets the same check.
- The work packet carries the name only. The agent reads the files when it
  starts the task. It sends the value to the worker over its stdin, never in
  its environment or arguments. A missing directory fails the task with a
  message that names the secret and the path.
- The value has the shape of a stored secret: one field per key of the
  Secret. The field name is the file name, and the field value is the file
  content, byte for byte. A key that is not UTF-8 text fails the task.
- The server never reads the value. It needs no `CLOACINA_SECRET_KEK` for a
  workflow secret. A single-trust server reads the same path from its own
  filesystem for a task in its process. An agent run by hand, or a
  single-trust server, can read another directory with
  `CLOACINA_WORKFLOW_SECRETS_DIR`. The Docker actuator mounts nothing and
  logs a warning.
- A name is a workflow secret or a stored secret, not both.
  `POST .../secrets` refuses the name of a workflow secret with `409`.
- An entry that the file no longer lists stops at once: the next task of
  the packages does not get the value. A tenant that the file no longer lists keeps
  its workflow secrets, as it keeps its pools.
- An agent from a release with no workflow secrets ignores the names in the
  work packet. Its task gets `secret not granted` from `context.secret`,
  never a value. Update the agents before you use workflow secrets.

The limits of the boundary:

- Secrets are tenant-scoped or global. Every pool of the tenant mounts every
  workflow secret of the tenant. Any task in any pool of the tenant can read
  the mounted files, `inline` or not. The package list decides which tasks
  get the value through `context.secret`, not which tasks can read it. A
  value that must not reach the other tasks of a team belongs in a separate
  tenant.
- The grant is per package, not per workflow. The workflows of one package
  share its workflow secrets.
- The server cannot remove a value of a workflow secret from a context that
  a task returns, because it never reads the value. The agent masks the
  exact value in the output of the attempt, as for a stored secret.
- Nothing clears the memory of a value after use, for a workflow secret or a
  stored secret.
