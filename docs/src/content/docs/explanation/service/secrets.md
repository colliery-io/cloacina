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
**parameters** — plain values that travel with the run: they land in the
`schedules.params` row and are merged into the run's `Context` as ordinary
top-level keys, so they are visible in the fires log and execution history. That
visibility is the point of a parameter.

A secret is shaped like a parameter and declared next to the parameters, but
it is delivered another way. Its plaintext must never be in a durable record.
A parameter stored encrypted would not do: its value would still be in the
`Context` and the fires log at run time. So a secret is resolved through a
path of its own, apart from the context.

## Encrypted at rest: per-tenant data keys

Secrets are encrypted with **envelope encryption**:

- Each tenant has its own **data key (DEK)** — 32 random bytes generated on
  first use. A secret's field map is serialized and encrypted under the tenant
  DEK with AES-256-GCM.
- The DEK itself is never stored in the clear. It is **wrapped** (encrypted)
  under the server's **key-encryption key (KEK)**, supplied to the server as the
  `CLOACINA_SECRET_KEK` environment variable (base64 or hex of exactly 32
  bytes). Unwrapping happens only server-side, and the plaintext DEK and field
  values live only transiently in memory.
- Each ciphertext is **bound** to where it belongs, through the AES-GCM
  associated data. The wrapped DEK is bound to its tenant
  (`cloacina:dek:v1:<org_id>`), and a secret's field map to its tenant and its
  name (`cloacina:secret:v1:<org_id>:<name>`). A row copied in the database to
  another tenant's schema, or to another secret name, does not decrypt there.
  `<org_id>` is derived from the tenant name, so a tenant's secrets are bound
  to its name. `v1` marks the format.

A data key per tenant keeps a rotation or a leaked key to one tenant, the
same boundary as the rest of the server. If `CLOACINA_SECRET_KEK` is unset or
not valid, secrets are off: the secret routes answer `503`, and a task that
reads a secret gets an error. Nothing falls back to plaintext.

## The no-leak guarantee

The load-bearing property is that a secret's plaintext **never** enters a
durable record: not the `Context`'s serialized data, not `schedules.params`, not
the fires log, not audit rows, not execution history.

This is enforced structurally, not by convention:

- A task reads secrets through a dedicated accessor
  (`context.secret("name")`), which is backed by a runtime-only resolver handle
  on the execution scope. That handle is **not** part of the serialized context
  — serializing a `Context` writes only its data map, so a resolved value has
  nowhere to be written to.
- When an instance binds a param to a secret reference (see below), the
  reference is routed away from the plaintext param map into a separate
  name-to-name alias map that carries **no values** — only which secret a
  declared binding points at.
- The resolver handle is redacted from debug output, and the server KEK is never
  logged or rendered.

The value appears in plaintext **only** transiently, inside the task's execution
scope, at the moment it reads the accessor.

## Delivery to the fleet: per-execution envelope wrap

When a task runs in the process that holds the KEK (embedded use, the daemon,
a server with `--single-trust`), the secret is resolved straight into the
accessor and nothing crosses a wire.

On the [agent fleet](../execution-agent-fleet/), the agent is a separate
process, and the KEK must never leave the server. Delivery therefore wraps
each secret for one execution, with HPKE (hybrid public-key encryption,
RFC 9180):

1. Each agent makes a pool of one-time key pairs and sends the public halves,
   each with a key id, when it registers. The server keeps the public halves
   in one table (`cloacina_global.fleet_agent_keys`), so each server replica
   uses the same pool. Each heartbeat answer gives the number of keys that
   the pool needs to reach its target (32). The agent makes that many and
   sends them (`POST /v1/agent/keys`).
2. For each secret-bearing dispatch, the server resolves the secret, **consumes
   exactly one** of that agent's one-time public keys, and HPKE-wraps the value
   to it. A key is taken with one delete of its row: of two replicas that pick
   the same key, only the one whose delete removed the row uses it. Only the
   resulting ciphertext and the key id ride in the work packet.
3. The agent looks up the matching private key, unwraps **once** into memory,
   discards the key, and serves the value to the task body through the same
   `context.secret(...)` accessor.

Each execution gets a fresh single-use key, so a captured ciphertext cannot
be replayed: the associated data binds it to one agent, one execution and one
secret name. The agent never holds the KEK and never stores the plaintext. A
key is never used twice.

When the chosen agent has no key left, the task **waits**. It stays `Ready`,
keeps its attempt count, and has the wait reason `secret_keys`. The server
tries the dispatch again after 2 s. The next heartbeat of the agent fills the
pool again. The agent keeps at most 128 private keys, and drops the oldest
keys after that number. So keys that the server does not hold any more (for
example, after the server removed an agent row and the agent registered
again) do not collect. The server deletes the keys of an agent with its
roster row.

## Authorization is tenant scope

A workflow reads secrets of its own tenant only. The store keys every lookup
by the tenant's `org_id`, so the same secret name in two tenants is two
separate secrets. To keep two workloads' secrets apart, give them separate
tenants. Inside a tenant, a task reads only the secrets its package declares
(below). Creating, rotating, listing and deleting a tenant's secrets needs
the tenant's `admin` role (`secrets.manage`): even the field names count as
sensitive.

## Inside a tenant: a task reads the secrets its package declares

On `cloacina-server`, a task reads only the secrets its package declares. The
compiler stores the declared names in the package's metadata document. The
grant of a task is, for each declared name, the stored secret the run binds to
it with a `$secret` reference, or the name itself when the run binds none.
The bindings come from the run's first context, as the caller wrote it: a
task cannot change them for a later task by writing the reserved key into its
output.

- **On the fleet**, the server sends an agent only the secrets of the grant.
  A dispatch whose context names a secret outside the grant is refused before
  anything is resolved. On the agent, a name the work packet does not carry is
  refused.
- **In the server process** (single trust), the server's resolver answers each
  task only the names of its grant. Tenant code in the server process shares
  the process and the server KEK, so this gate does not hold against code that
  reads the process memory; on agents it does.
- **A refusal** is `secret not granted: <name>: package <package> does not
  declare it` (`PermissionError` in Python). The server writes an audit row,
  action `secret.refused`, with the tenant, the secret name, the package, its
  version, the task and the run. A refusal on an agent is in the task's error
  and the agent's log.
- **A package with no declaration** reads no secret: one with no metadata
  document, and one built before `secrets(...)` that declares none.

Embedded use and `cloacinactl daemon` keep the trusted resolver: the host owns
the KEK and the code, and a task reads any secret of its tenant.

A WASM constructor is handed a resolver restricted to the secret names its
constructor grant lists, denying an ungranted name before any decrypt.

## Reads are metadata-only

No route returns a value. Listing or getting a secret returns its name, its
field names and timestamps, never a plaintext or a ciphertext. A rotation
replaces the whole field map in place, with no versions: the next run sees
the new value, and an execution in flight keeps the copy it resolved.
Workflows name secrets, so a rotation needs no code change and no new
instance.

## See also

- [Manage Secrets](../../../how-to/service/manage-secrets/): create, rotate, list and delete.
- [Use Secrets in a Workflow](../../../how-to/workflows/use-secrets/): declare, read and bind secrets.
- [Security Model](../security-model/#what-a-stored-secret-is-bound-to): the trust model and the binding of stored secrets.
- [Capability Grants](../../primitives/constructors/grants/): the grant grammar of the `secrets` allow-list.
