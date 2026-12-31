---
title: "Database Providers"
description: "The members, config, params and environment variables of the first-party database providers"
sidebar:
  order: 9
---

This page describes the first-party database providers. Each one is a
**native** provider: it runs on the agents of the tenant, and its grants are
advisory. To use a member, see [Consume a Constructor
Provider](../../how-to/constructors/consume-a-provider/).

## `cloacina-provider-postgres`

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `query` | task | `connection`, `sql`, `max_rows`, `params_key` | the parameters | `rows`, `row_count` |
| `execute` | task | `connection`, `sql`, `params_key` | the parameters | `rows_affected` |
| `query_to_file` | task | `connection`, `sql`, `format`, `path`, `params_key` | the parameters, `output_path` | `file_path`, `row_count` |
| `rows_present` | trigger | `connection`, `sql`, `max_rows` | none | `rows`, `row_count` |
| `new_rows` | trigger | `connection`, `table`, `column`, `select`, `filter`, `start`, `max_rows`, `key` | none | `rows`, `row_count` |

A consumer can leave out a config field that has a default:

| Field | Default |
|---|---|
| `max_rows` | `1000` |
| `params_key` | `sql_params` |
| `select` | `*` |
| `filter` | none |
| `start` | none: start above the largest value at the first poll |
| `key` | none |

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `connection` | string | The name of the connection. It selects the environment variables. Letters, digits and `_` only. |
| `sql` | string | The SQL. `$1`, `$2`, ... take the values of the parameters. A trigger's `sql` has no parameters. |
| `max_rows` | integer | `query` and `rows_present`: more rows than this fail the task or the poll. `new_rows`: the most rows in one fire. |
| `format` | string | `parquet` or `csv`. |
| `path` | string | The file that `query_to_file` writes. The directory must exist. An existing file is replaced. |
| `params_key` | string | The context key of the parameters. Default `sql_params`. |
| the parameters | JSON array, optional | The values of `$1`, `$2`, ..., in order, at the key that `params_key` names. JSON `null` is SQL `NULL`. |
| `output_path` | string, optional | A path for one run, in place of `path`. |
| `table` | string | `new_rows`: the table, as SQL (`orders` or `sales.orders`). |
| `column` | string | `new_rows`: a column whose value goes up for each new row, for example an `id` or a time of insert. |
| `select` | string | `new_rows`: the select list of the rows in the fire context, for example `*`. |
| `filter` | string | `new_rows`: a SQL condition that the rows must also meet, or empty. |
| `start` | string | `new_rows`: the value to start above, or empty. See below. |
| `key` | string | `new_rows`: a unique column that orders rows with one `column` value, or empty. See below. |

`table`, `column`, `select`, `filter` and `key` are SQL text that the trigger puts
in its query. They come from the workflow code, not from the context.

By default, the task members read their parameters from the context key
`sql_params`.
When two members in one workflow need different values, give each one its
own `params_key`, for example `params_key = "order_params"`.

### `new_rows` and its cursor

`new_rows` keeps the largest `column` value of its last fire in its cursor,
`{"last": <value>}`. The engine stores the cursor, so a fire after a restart
has only the rows that came after the last fire.

- With no cursor and an empty `start`, the first poll stores the largest
  value now and does not fire. Rows that come later fire.
- With no cursor and a `start`, rows above `start` fire. The trigger reads
  `start` as JSON when it is JSON (`0`), else as a string
  (`2026-01-01T00:00:00Z`).
- One fire has at most `max_rows` rows, in `column` order. The next polls
  fire on the rest.
- A row with `NULL` in `column` never fires.

Use a column whose values increase in commit order, for example an identity
column or a time of insert. If two rows can have one `column` value (two rows
with one timestamp), set `key` to a unique column, for example the primary
key. The trigger then orders on `column` and `key`, and its cursor is
`{"last": <value>, "key": <key>}`. Without `key`, a fire that stops at
`max_rows` between rows with one value loses the rest of them.

The trigger can still miss a transaction that commits after a later row,
with or without `key`. When you add `key` to a trigger that has a cursor,
its next poll compares `column` only, and the cursor after it has the key.

`rows_present` keeps no cursor: it fires on each poll while its query returns
rows.

### Environment variables

The members read the connection settings from the environment of the agent.
On Kubernetes, put them in the `cloacina-tenant-env` Secret of the tenant (see
[Give the agents of a tenant their provider
credentials](../../how-to/service/deploy-an-execution-agent-fleet/#give-the-agents-of-a-tenant-their-provider-credentials)).
`<CONNECTION>` is the `connection` value in upper case.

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
  A certificate that neither trusts fails the call, and the message says to
  set `SSLROOTCERT`. A server with no TLS fails with `require`.
- An agent reads a changed value when it restarts.
- A missing variable fails the task or the poll, and the message names the
  variable.

One process keeps one connection pool for each set of settings. The members
that use the same settings share the pool.

### Types

| Postgres | JSON in the context | In a file |
|---|---|---|
| `bool` | boolean | `Boolean` |
| `int2`, `int4`, `int8`, `oid`, `"char"` | number | `Int64` |
| `float4`, `float8` | number | `Float64` |
| `numeric` | string with each digit (`"12.50"`) | text |
| `text`, `varchar`, `bpchar`, `name` | string | text |
| `json`, `jsonb` | any JSON value | text |
| `uuid` | string | text |
| `date` | `YYYY-MM-DD` | `Date32` |
| `time` | `HH:MM:SS[.ffffff]` | `Time64` (microseconds) |
| `timestamp` | `YYYY-MM-DDTHH:MM:SS[.ffffff]` | `Timestamp` (microseconds) |
| `timestamptz` | RFC 3339 in UTC (`2026-12-03T04:05:06Z`) | `Timestamp` (microseconds, UTC) |
| `bytea` | hex with a `\x` prefix | binary |

A parameter can also be a JSON number for `numeric`. Another type (an array,
an interval, a range) fails, and the message names the column or the
parameter. Cast it in the SQL, for example `tags::text`.

In CSV, `query_to_file` writes a value as in the JSON column, and `NULL` as an
empty field. It writes to a temporary file in the same directory, then
renames the file. Thus a failed query leaves no file at the path.

### Example

```rust
#[workflow(name = "export_orders")]
pub mod export_orders {
    use super::*;

    constructor!(
        id = "export",
        from = "cloacina-provider-postgres@0.2.0",
        constructor = "query_to_file",
        runtime = "native",
        config = {
            connection = "warehouse",
            sql = "SELECT * FROM orders WHERE created_at >= now() - interval '1 day'",
            format = "parquet",
            path = "/data/out/orders.parquet",
        },
    );
}

#[trigger(
    on = "export_orders",
    poll_interval = "60s",
    from = "cloacina-provider-postgres@0.2.0",
    constructor = "new_rows",
    runtime = "native",
    config = {
        connection = "warehouse",
        table = "orders",
        column = "id",
        select = "id, customer, total",
        filter = "status = 'paid'",
        start = "",
        max_rows = 500,
    },
)]
pub struct NewPaidOrders;
```

The agents of the tenant need `POSTGRES_WAREHOUSE_HOST`,
`POSTGRES_WAREHOUSE_USER` and `POSTGRES_WAREHOUSE_PASSWORD`.

## `cloacina-provider-mysql`

The MySQL provider has the members of the postgres provider, with the same
config, params and context keys. The `new_rows` cursor works in the same way.
These items are different:

- The SQL is MySQL SQL. Each `?` takes the next value of the parameters.
- The variables start with `MYSQL_<CONNECTION>_`. A member needs `HOST`,
  `USER` and `PASSWORD`. The defaults of the others: `PORT` `3306`,
  `DATABASE` the user name, `SSLMODE` `require`, `POOL_SIZE` `4`.
  `SSLROOTCERT` has no default.
- With `SSLMODE=require`, the member checks the server certificate against
  the Mozilla roots that the driver carries and the PEM file in `SSLROOTCERT`.
- Each connection sets `time_zone = '+00:00'`, so `TIMESTAMP` values are in
  UTC.
- MySQL does not tell the client the types of the parameters. Thus a JSON
  value binds by its own kind. A number binds as a number and a string as a
  string. `true` binds as `1`, and an array or an object as JSON text. The
  server converts the value to the type of the column.

### Types

| MySQL | JSON in the context | In a file |
|---|---|---|
| `TINYINT` (and `BOOL`), `SMALLINT`, `MEDIUMINT`, `INT`, `BIGINT`, `YEAR` | number | `Int64` (`UInt64` for `BIGINT UNSIGNED`) |
| `BIT` | number | `UInt64` |
| `FLOAT`, `DOUBLE` | number | `Float64` |
| `DECIMAL` | string with each digit (`"12.50"`) | text |
| `CHAR`, `VARCHAR`, `TEXT`, `ENUM`, `SET` | string | text |
| `BINARY`, `VARBINARY`, `BLOB` | hex with a `\x` prefix | binary |
| `JSON` | any JSON value | text |
| `DATE` | `YYYY-MM-DD` | `Date32` |
| `TIME` | `[-]HH:MM:SS[.ffffff]`, also above 24 hours | text |
| `DATETIME` | `YYYY-MM-DDTHH:MM:SS[.ffffff]` | `Timestamp` (microseconds) |
| `TIMESTAMP` | RFC 3339 in UTC (`2026-12-03T04:05:06Z`) | `Timestamp` (microseconds, UTC) |

A spatial type fails, and the message names the column. Cast it in the SQL,
for example `ST_AsText(g)`.

## `cloacina-provider-duckdb`

The DuckDB provider has the members of the postgres provider. These items
are different:

- Each member takes `database` in place of `connection`: the path of the
  database file, or `:memory:`. DuckDB makes the file when it does not exist.
  The members of one process that name `:memory:` share one database. On an
  agent, two tasks usually run in two processes: do not pass data between tasks
  in `:memory:`.
- A local database file has no credentials. For objects in S3, see below.
- The SQL is DuckDB SQL. Each `?` takes the next value of the parameters. A
  JSON value binds by its own kind, as in the MySQL provider.
- `query_to_file` writes Parquet with DuckDB's `COPY ... TO`, so a Parquet
  file has DuckDB's types. It writes CSV as the other two providers do, with
  the same text forms.
- Only one process at a time can open a database file. A second process that
  opens it fails with DuckDB's lock error, `Could not set lock on file`. The
  process keeps the file open until it ends.
  - An embedded runner and a server with `--single-trust` run all calls in one
    process. There, calls on one file run at the same time.
  - An agent runs each task and each poll in a
    [worker process](../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).
    Two tasks that use one file at the same time fail with the lock error. A
    warm worker keeps the file open while it is idle. Give each task its own
    file, or start the agent with `--warm-workers 0` and run the tasks one after
    the other.
- DuckDB has no async API. Each call runs on a blocking thread, so a long
  query does not stop the other members of the agent.

### Objects in S3

A member reads and writes objects in S3 with `s3://` paths in its SQL, for
example `read_parquet('s3://bucket/sales/*.parquet')`, and with an `s3://`
`path` in `query_to_file`.

- On the first call that names `s3://`, the member installs and loads DuckDB's
  `httpfs` extension. DuckDB downloads it from its extension site. For an
  agent with no access to that site, set one of these variables on the agent:
  - `DUCKDB_EXTENSION_REPOSITORY`: the URL of a mirror of DuckDB's extension
    site.
  - `DUCKDB_EXTENSION_DIRECTORY`: a folder in the agent image that holds the
    extension. Install it into that folder when you build the image, with the
    DuckDB version of the provider.
- The credentials come from the AWS SDK credential chain: the `AWS_*`
  variables, a profile, or the workload identity of the agent. The member
  gives the current credentials to DuckDB before each call.
- `s3_region` and `s3_endpoint` are config fields with an empty default. Empty
  `s3_region`: the region of the chain (`AWS_REGION`). Empty `s3_endpoint`:
  AWS, or `AWS_ENDPOINT_URL`. With an endpoint, DuckDB uses path-style
  addressing.
- If you set `SSL_CERT_FILE`, DuckDB also uses it as its CA certificate file.
- All members that use S3 on one `database` must have the same `s3_region`
  and `s3_endpoint`. A member with other values fails; give it another
  `database`.
- `query_to_file` writes Parquet to S3 with DuckDB. For CSV, it writes a
  local temporary file first and then copies it to S3. Thus the CSV has the
  same text forms as a local file.

### Types

| DuckDB | JSON in the context |
|---|---|
| `BOOLEAN` | boolean |
| `TINYINT` to `BIGINT`, `UTINYINT` to `UBIGINT` | number |
| `HUGEINT`, `UHUGEINT` | number; a string when the value does not fit 64 bits |
| `FLOAT`, `DOUBLE` | number |
| `DECIMAL` | string with each digit (`"12.50"`) |
| `VARCHAR`, `ENUM` | string |
| `BLOB` | hex with a `\x` prefix |
| `DATE` | `YYYY-MM-DD` |
| `TIME` | `HH:MM:SS[.ffffff]` |
| `TIMESTAMP` | `YYYY-MM-DDTHH:MM:SS[.ffffff]` |
| `TIMESTAMPTZ` | RFC 3339 in UTC (`2026-12-03T04:05:06Z`) |
| `LIST`, `ARRAY` | array |
| `STRUCT` | object |

Another type (an `INTERVAL`, a `MAP`) fails, and the message names the
column. Cast it in the SQL, for example `CAST(col AS VARCHAR)`.
