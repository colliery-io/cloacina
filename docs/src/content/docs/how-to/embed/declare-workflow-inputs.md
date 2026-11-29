---
title: "Declare and validate workflow inputs"
description: "Declare typed input params on a workflow with #[workflow(params(...))]; they surface as JSON-Schema-typed slots on the API and are validated at execute time (CLOACI-I-0128)."
sidebar:
  order: 19
---

By default, a workflow accepts a free-form execution context: any JSON object.
Then a caller (or the UI) cannot know which inputs the workflow expects. With
**declared params** (CLOACI-I-0128), you write the inputs of the workflow,
their types and their defaults in the workflow attribute. The declaration
gives two results:

- **Documentation**: The workflow API shows each param as a slot with a JSON
  Schema type. A UI can use the slots to show a typed execute form.
- **Validation**: When you start an execution, the server validates the
  context against the declaration. If the context does not agree, the server
  rejects the request before the execution starts.

A workflow with no `params(...)` does not change. Its context stays
free-form, and the server does not validate it.

## Declare params

Add a `params( … )` clause to the `#[workflow]` attribute. Each entry is
`name: Type`, with an optional `= default`:

```rust
use cloacina::{task, workflow, Context, TaskError};

#[workflow(
    name = "analytics_workflow",
    description = "Analytics and data processing workflow",
    params(
        source_id: String,        // required (no default)
        batch_size: u32 = 500,    // optional, defaults to 500
    )
)]
pub mod analytics_workflow {
    use super::*;

    #[task]
    pub async fn extract_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        // `source_id` and `batch_size` are in the context.
        Ok(())
    }
}
```

- A param **without** a default is **required**.
- A param **with** a default is **optional**. You can omit it when you start
  an execution.
- The type can be each `T: serde::Serialize + schemars::JsonSchema`: a scalar,
  or a struct or enum that derives `JsonSchema`. The `schemars` crate makes
  the JSON Schema.

### Python

A packaged Python workflow declares params with the
`@cloaca.workflow_params(...)` decorator. Put the decorator on one task in
the workflow module. The compiler reads the decorator from the source when it
compiles the package. At runtime, the decorator does nothing:

```python
import cloaca

@cloaca.workflow_params(
    source_id=str,            # required
    batch_size=(int, 500),    # optional, with default
)
@cloaca.task(dependencies=[])
def prepare(context):
    return context
```

The compiler changes the Python types to JSON Schema types: `str`→string,
`int`→integer, `float`→number, `bool`→boolean, `list`→array,
`dict`→object. The compiler ignores a param of a different type. Use
`(type, default)` for an optional param. The server shows and validates
Python params in the same way as Rust params.

## Where the params show

After the server loads the package, it shows each param as an `InputSlot` in
the workflow detail API (`GET /v1/tenants/{tenant}/workflows/{name}`). The
slots are in the `declared_params` field:

```json
{
  "workflow_name": "analytics_workflow",
  "declared_params": [
    { "name": "source_id",
      "schema": { "$schema": "https://json-schema.org/draft/2020-12/schema",
                  "title": "String", "type": "string" },
      "required": true, "encrypted": false },
    { "name": "batch_size",
      "schema": { "$schema": "https://json-schema.org/draft/2020-12/schema",
                  "title": "uint32", "type": "integer", "format": "uint32", "minimum": 0 },
      "required": false, "default": 500, "encrypted": false }
  ]
}
```

A UI reads `declared_params` to show a typed execute form, not a raw JSON
text field. The `encrypted` field is `true` for a secret slot. For secrets,
see [Use secrets](../../workflows/use-secrets/).

## Validation when an execution starts

When you start an execution of a workflow with declared params
(`POST /v1/tenants/{tenant}/workflows/{name}/execute`), the server validates
the context against the declaration. The server rejects the request in these
conditions:

- A **required** param (with no default) is **missing**.
- The value of a param does not agree with the top-level JSON Schema `type`
  of the param.

If the validation fails, the server returns **`400`** with the code
`workflow_input_invalid`. The `error` field gives a message for each bad
field, separated by `; `. For example:

```json
{ "error": "invalid execution context: missing required param 'source_id'",
  "code": "workflow_input_invalid" }
```

The server does not validate the context of a workflow with no declared
params.

> **Scope.** The validation checks that each required param is present and
> that its top-level `type` is correct. It does not validate nested schemas
> (nested struct fields, enums, constraints). If a schema has no top-level
> `type`, the server accepts each value for it.

## Related: inject input into a graph

An operator can also give typed JSON to a running computation graph for a
manual check. The server encodes the JSON:

- **Reactor fire**: `POST /v1/health/reactors/{name}/fire`
  (`cloacinactl reactor fire <name> --input source=<json>`).
- **Accumulator inject**: `POST /v1/health/accumulators/{name}/inject`
  (`cloacinactl accumulator inject <name> --event <json>`).

The server changes the JSON to the wire encoding of the boundary. It writes
an audit record for each injection and marks it as an operator injection.
