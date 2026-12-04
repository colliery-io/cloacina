# cloacina-provider-postgres

Postgres members for cloacina workflows. The provider is **native**: it runs
on the agents of the tenant, and its grants are advisory.

## Members

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `query` | task | `connection`, `sql`, `max_rows`, `params_key` | the parameters (optional) | `rows`, `row_count` |
| `execute` | task | `connection`, `sql`, `params_key` | the parameters (optional) | `rows_affected` |
| `query_to_file` | task | `connection`, `sql`, `format`, `path`, `params_key` | the parameters, `output_path` (both optional) | `file_path`, `row_count` |
| `rows_present` | trigger | `connection`, `sql`, `max_rows` | none | `rows`, `row_count` |
| `new_rows` | trigger | `connection`, `table`, `column`, `select`, `filter`, `start`, `max_rows`, `key` | none | `rows`, `row_count` |

- `connection`: the name of the connection. It selects the environment
  variables, see below. Letters, digits and `_` only.
- `sql`: the SQL. `$1`, `$2`, ... take the values of the parameters, in order.
- `max_rows`: the most rows that `query` takes. A result with more rows fails
  the task. Add a `LIMIT`, or write a large result to a file.
- `params_key`: the context key of the parameters, a JSON array. Default
  `sql_params`. JSON `null` is SQL `NULL`. Give two members in one workflow
  their own keys.
- `rows`: an array of objects, one for each row, keyed by column name.
- `format`: `parquet` or `csv`.
- `path`: the file that `query_to_file` writes. Its directory must exist. An
  existing file is replaced. `output_path` in the context replaces `path` for
  one run, for example a path with the date of the run.

`query_to_file` has no row cap: it writes the rows as they come, and the
context gets only the path and the count. It writes to a temporary file in the
same directory and renames it at the end, so a failed query leaves no file at
the path. Put the file where the next task can read it, for example on a
volume of the agent or a mounted bucket.

The trigger members and their cursor are described on the docs page
[Database Providers](https://colliery-io.github.io/cloacina/reference/providers/).

```rust
constructor!(
    id = "open_orders",
    from = "cloacina-provider-postgres@0.1.0",
    constructor = "query",
    runtime = "native",
    config = {
        connection = "warehouse",
        sql = "SELECT id, total FROM orders WHERE status = $1",
        max_rows = 1000,
    },
);
```

An upstream task puts `sql_params` in the context, for example `["open"]`.

## Environment variables

A member reads its connection settings from the environment of the agent.
On Kubernetes, put them in the `cloacina-tenant-env` Secret of the tenant.
`<CONNECTION>` is the `connection` config in upper case: `warehouse` reads
`POSTGRES_WAREHOUSE_HOST`.

| Variable | Required | Default |
|---|---|---|
| `POSTGRES_<CONNECTION>_HOST` | yes | |
| `POSTGRES_<CONNECTION>_USER` | yes | |
| `POSTGRES_<CONNECTION>_PASSWORD` | yes | |
| `POSTGRES_<CONNECTION>_PORT` | no | `5432` |
| `POSTGRES_<CONNECTION>_DATABASE` | no | the user name |
| `POSTGRES_<CONNECTION>_SSLMODE` | no | `require` |
| `POSTGRES_<CONNECTION>_SSLROOTCERT` | no | none |
| `POSTGRES_<CONNECTION>_POOL_SIZE` | no | `4` |

- `SSLMODE` is `require` or `disable`. With `require`, the member checks the
  server certificate against the system roots and the PEM file in
  `SSLROOTCERT`.
- The password is in its own variable, so the deployment team can rotate it
  alone. An agent reads a new value when it restarts.
- A missing variable fails the task with a message that names it.

## Connections

The process keeps one connection pool for each set of settings. Calls of all
members that use the same settings share that pool. A call waits for a free
connection when all of them are in use.

## Types

The statement is prepared first. Each value of the parameters is converted to
the type that the server expects for its position.

| Postgres | JSON |
|---|---|
| `bool` | boolean |
| `int2`, `int4`, `int8`, `oid`, `"char"` | number |
| `float4`, `float8` | number |
| `numeric` | string, with every digit (`"12.50"`); a param can also be a number |
| `text`, `varchar`, `bpchar`, `name` | string |
| `json`, `jsonb` | any JSON value |
| `uuid` | string |
| `date` | string, `YYYY-MM-DD` |
| `time` | string, `HH:MM:SS[.ffffff]` |
| `timestamp` | string, `YYYY-MM-DDTHH:MM:SS[.ffffff]` |
| `timestamptz` | string, RFC 3339 in UTC (`2026-12-03T04:05:06Z`) |
| `bytea` | string, hex with a `\x` prefix |

In a file (`query_to_file`), the types are written as follows: integers as
`Int64`, floats as `Float64`, `numeric`, `json`, `jsonb` and `uuid` as text,
`bytea` as binary, and the date and time types as Parquet dates, times and
timestamps (`timestamptz` in UTC). In CSV, each value is written as in the
JSON column above; `NULL` is an empty field.

Another type (an array, an interval, a range) fails with a message that names
the column or the parameter. Cast it in the SQL, for example `tags::text` or
`$1::text::interval`.

## Tests

The tests need a Postgres: `angreal services up` starts one on port 15432.
`PG_TEST_HOST` and `PG_TEST_PORT` select another.

```bash
cargo test
```

`certify/` is the certify harness and the consumer fixture: it packages the
provider, and runs workflows that use each member on an embedded runner,
with a runner restart between two `new_rows` fires.

```bash
cd certify && cargo run
```
