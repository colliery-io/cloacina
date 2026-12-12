---
title: "Secrets"
description: "The encrypted sibling of a parameter — what a Secret is, how it is encrypted at rest, why its plaintext never reaches the context or logs, and how it is delivered to the fleet."
sidebar:
  order: 36
---

A **secret** is the encrypted sibling of a parameter: a named object of
named fields, in one tenant, such as `db_prod = { host, user, password }` or
`stripe = { api_key }`, encrypted at rest. One shape fits a database
connection, an API credential, or anything else a workflow must not carry in
the clear.

This page explains the model. To create and rotate secrets, see
[Manage Secrets](../../../how-to/service/manage-secrets/); to declare and
read them from a workflow, see
[Use Secrets in a Workflow](../../../how-to/workflows/use-secrets/).

## Params you can see, secrets you can't

A [workflow instance](../../primitives/scheduling/workflow-instances/) binds
**parameters**: plain values that travel with the run. They are stored in
`schedules.params` and merged into the run's `Context`, so they are visible
in the fires log and execution history. That visibility is the point of a
parameter.

A secret's plaintext must never be in a durable record. A parameter stored
encrypted would not do: its value would still be in the `Context` and the
fires log at run time. So a secret is resolved through a path of its own.

## Encrypted at rest: per-tenant data keys

Secrets use **envelope encryption**:

- Each tenant has its own **data key (DEK)**, 32 random bytes made on first
  use. A secret's field map is encrypted under it with AES-256-GCM.
- The DEK is stored **wrapped** under the server's **key-encryption key
  (KEK)**, `CLOACINA_SECRET_KEK` (base64 or hex of exactly 32 bytes). Only
  the server unwraps it, and the plaintext DEK and values live only briefly
  in memory.
- Each ciphertext is **bound** to where it belongs, through the AES-GCM
  associated data: the wrapped DEK to its tenant
  (`cloacina:dek:v1:<org_id>`), a field map to its tenant and name
  (`cloacina:secret:v1:<org_id>:<name>`). `<org_id>` is derived from the
  tenant name. A row copied to another tenant's schema, or to another secret
  name, does not decrypt there. The binding does not stop a person with
  write access to the database from deleting rows, or from putting back a
  row of the same tenant and name from a backup.

Signing keys and the OIDC refresh column are wrapped under the same KEK with
no associated data.

A data key per tenant keeps a rotation or a leaked key to one tenant, the
same boundary as the rest of the server. If `CLOACINA_SECRET_KEK` is unset or
not valid, secrets are off: the secret routes answer `503`, and a task that
reads a secret gets an error. Nothing falls back to plaintext.

## The no-leak guarantee

A secret's plaintext never enters a durable record: not the `Context`'s
data, not `schedules.params`, not the fires log, audit rows or execution
history. The structure enforces this:

- A task reads secrets through `context.secret("name")`, backed by a
  runtime-only resolver handle on the execution scope. Serializing a
  `Context` writes only its data map, so a resolved value has nowhere to be
  written to.
- A param bound to a secret reference goes into a separate alias map that
  holds names only, never values.
- The resolver handle is redacted from debug output, and the KEK is never
  logged.

## Delivery to the fleet: per-execution envelope wrap

When a task runs in the process that holds the KEK (embedded use, the daemon,
a server with `--single-trust`), the secret is resolved straight into the
accessor and nothing crosses a wire.

On the [agent fleet](../execution-agent-fleet/) the KEK must never leave the
server, so each secret is wrapped for one execution with HPKE (RFC 9180):

1. Each agent makes a pool of one-time key pairs and sends the public halves
   to the server, which keeps them in one table
   (`cloacina_global.fleet_agent_keys`) that every replica shares. Each
   heartbeat answer tells the agent how many keys to send to fill its pool.
2. For each dispatch that carries secrets, the server resolves them, takes
   one of that agent's public keys with one delete of its row (so no key is
   used twice, also across replicas), and wraps each value to it. Only the
   ciphertext and the key id are in the work packet.
3. The agent unwraps once into memory, discards the private key, and hands
   the secrets to the task's worker process over a pipe: not in its
   arguments or environment, and not in the agent's log.

The associated data binds a ciphertext to one agent, one execution and one
secret name, so a captured ciphertext cannot be replayed. The agent never
holds the KEK and never stores the plaintext.

When the agent has no key left, the task **waits**: it stays `Ready`, keeps
its attempt count, has the wait reason `secret_keys`, and is tried again
after 2 s, until the agent's next heartbeat fills the pool. It is never sent
without its secrets. The agent drops its oldest private keys past a fixed
number, so keys the server no longer holds do not collect; the server
deletes an agent's keys with its roster row.

A worker holds the secrets of the task it runs. In a
[warm worker](../execution-agent-fleet/#warm-workers) the next task gets
only its own: the worker overwrites the line that carried a task's secrets
once it has read it, and drops them when the task ends. The memory they were
in is not overwritten, and the next task is code of the same package and
tenant: package code that keeps a secret in a global keeps it for the next
task. Inline tasks of one tenant on the same agent share its memory, so a
task can find another running inline task's secrets there.

## Authorization is tenant scope

A workflow reads secrets of its own tenant only: the store keys every lookup
by the tenant's `org_id`, so the same name in two tenants is two secrets.
Managing a tenant's secrets needs its `admin` role (`secrets.manage`), as
even the field names count as sensitive.

## Inside a tenant: a task reads the secrets its package declares

On `cloacina-server`, the compiler stores the declared names in the
package's metadata document. A task's grant is, for each declared name, the
stored secret the run binds to it with a `$secret` reference, else the name
itself. The bindings come from the run's first context, as the caller wrote
it: a task cannot change them for a later task.

- **On the fleet**, the server sends an agent only the secrets of the grant.
  A dispatch whose context names a secret outside the grant is refused before
  anything is resolved. On the agent, a name the work packet does not carry is
  refused.
- **In the server process** (single trust), the resolver answers each task
  only the names of its grant. Tenant code there shares the process and the
  KEK, so this gate does not hold against code that reads the process
  memory; on agents it does.
- **A refusal** is `secret not granted` (`PermissionError` in Python), with
  an audit row `secret.refused`
  ([Use Secrets in a Workflow](../../../how-to/workflows/use-secrets/)).
- **A package with no declaration** reads no secret: one with no metadata
  document, and one built before `secrets(...)` that declares none.

Embedded use and `cloacinactl daemon` keep the trusted resolver: the host owns
the KEK and the code, and a task reads any secret of its tenant. A WASM
constructor gets only the names its
[constructor grant](../../primitives/constructors/grants/) lists.

## Provider credentials come from the environment

A Kubernetes Secret is not a Cloacina secret. A member of a
[provider](../../../reference/providers/) reads its credentials (a database
password, an API token) from environment variables, not from
`context.secret`. On Kubernetes, the variables of a tenant come from the
Kubernetes Secret `cloacina-tenant-env` in the namespace of the tenant. The
diagram shows the path of a variable from that Secret to a member. For all
containers, see [The system](../../engine/architecture-overview/#the-system).

```mermaid
C4Component
    title Components that give a variable to a member

    Container(server, "cloacina-server", "Rust, axum", "The HTTP and WebSocket API, a runner for each tenant, and the fleet control loops.")
    System_Ext(kubernetes, "Kubernetes", "Runs the agents and the compiler of each tenant.")
    System_Ext(tenant_env, "cloacina-tenant-env", "A Kubernetes Secret. Holds the variables that the providers of the tenant read.")

    Container_Boundary(agent, "cloacina-agent") {
        Component(agent_process, "Agent process", "Rust", "Gets the work of its tenant, and starts a worker process for a task.")
        Component(worker_process, "Worker process", "Rust", "Loads a package and runs one task of it.")
        Component(constructor_loader, "constructor_loader", "Rust, fidius", "Loads a member of a provider for the package.")
        Component(native_member, "Native member", "Native library", "Reads each variable of its process.")
        Component(wasm_member, "WASM member", "WASM component", "Reads only the variables that its env grant names.")
    }

    Rel(server, kubernetes, "Applies the Deployment, with envFrom", "Kubernetes API")
    Rel(kubernetes, tenant_env, "Reads each key")
    Rel(kubernetes, agent_process, "Starts with each key as a variable")
    Rel(agent_process, worker_process, "Starts with its own environment")
    Rel(worker_process, constructor_loader, "Calls load_constructor_node")
    Rel(constructor_loader, native_member, "Loads into the process")
    Rel(constructor_loader, wasm_member, "Loads in a sandbox, with the granted variables")

    UpdateRelStyle(server, kubernetes, $offsetY="-100")
    UpdateRelStyle(kubernetes, tenant_env, $offsetY="-100")
    UpdateRelStyle(kubernetes, agent_process, $offsetX="-190", $offsetY="-50")
    UpdateRelStyle(agent_process, worker_process, $offsetY="-90")
    UpdateRelStyle(worker_process, constructor_loader, $offsetY="-90")
    UpdateRelStyle(constructor_loader, native_member, $offsetX="-70", $offsetY="-35")
    UpdateRelStyle(constructor_loader, wasm_member, $offsetX="60")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The deployment team makes and fills `cloacina-tenant-env`. Cloacina does not
make it, change it or read it. The reference is optional: an agent starts
when the namespace has no such Secret. A variable that the server sets for
the agent (`CLOACINA_SERVER`, `CLOACINA_API_KEY`, `CLOACINA_AGENT_ID`) keeps
its value when the Secret has the same name. The agent takes
`CLOACINA_API_KEY` out of its environment at start, so a worker process and
a member do not get it.

A pod reads only the Secrets of its own namespace, so the agents of a tenant
do not get the variables of a different tenant. Inside a tenant, each native
member of each package can read each variable. A WASM member gets a variable
only when its [constructor grant](../../primitives/constructors/grants/)
names it in `env`. A change of the Secret reaches an agent when its pod
starts again. To make the Secret, see
[Give the agents of a tenant their provider credentials](../../../how-to/service/deploy-an-execution-agent-fleet/#give-the-agents-of-a-tenant-their-provider-credentials).

## Workflow secrets come from Kubernetes Secrets

A tenants file can declare a **workflow secret**: a name, a Kubernetes Secret
in the namespace of the tenant, and the packages whose tasks get it. The
server stores the names only, and never reads the value. The Kubernetes
actuator mounts the Secret in each pool of the tenant. At dispatch, the
server checks the package of the task, and the work packet carries the name.
The agent reads the mounted files and gives the value to the task through
`context.secret`.

The boundary is the tenant, not the package. Every pool of the tenant
mounts every workflow secret of the tenant, so any task of the tenant can
read the files. The package list decides which tasks get the value through
`context.secret`, not which tasks can read it. The grant is per package, so
the workflows of one package share it. A pool can also name its own
Kubernetes Secrets, as variables or files, with no package check. See
[Workflow secrets of the tenants file](../../../how-to/workflows/use-secrets/#workflow-secrets-of-the-tenants-file)
and [Give a pool its own Secrets](../../../how-to/service/deploy-an-execution-agent-fleet/#give-a-pool-its-own-secrets).

## Reads are metadata-only

No route returns a value: listing or getting a secret returns its name, its
field names and timestamps. A rotation replaces the whole field map in
place, with no versions: the next run sees the new value, and an execution
in flight keeps the copy it resolved. Workflows name secrets, so a rotation
needs no code change and no new instance.

## See also

- [Manage Secrets](../../../how-to/service/manage-secrets/): create, rotate, list and delete.
- [Use Secrets in a Workflow](../../../how-to/workflows/use-secrets/): declare, read and bind secrets.
- [Declare Tenants in Git](../../../how-to/service/declare-tenants-in-git/): workflow secrets and pool Secrets in the tenants file.
