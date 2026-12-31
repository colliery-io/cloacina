# cloacina-provider-duckdb

DuckDB members for cloacina workflows. The provider is **native**: it runs on
the agents of the tenant, and its grants are advisory. It carries DuckDB,
built from source, with no extensions.

## Members

The members are the members of `cloacina-provider-postgres`, with `database`
in place of `connection`. The SQL is DuckDB SQL, with `?` for each parameter.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `query` | task | `database`, `sql`, `max_rows`, `params_key` | the parameters (optional) | `rows`, `row_count` |
| `execute` | task | `database`, `sql`, `params_key` | the parameters (optional) | `rows_affected` |
| `query_to_file` | task | `database`, `sql`, `format`, `path`, `params_key` | the parameters, `output_path` (both optional) | `file_path`, `row_count` |
| `rows_present` | trigger | `database`, `sql`, `max_rows` | none | `rows`, `row_count` |
| `new_rows` | trigger | `database`, `table`, `column`, `select`, `filter`, `start`, `max_rows`, `key` | none | `rows`, `row_count` |

- `database`: the path of the database file, or `:memory:`. DuckDB makes the
  file when it does not exist. All members of one process that name
  `:memory:` share one in-memory database.
- `query_to_file` writes Parquet with DuckDB's `COPY ... TO` (DuckDB's
  types), and CSV with `cloacina-tabular`, in the text forms of the postgres
  and mysql providers.

The docs page [Database
Providers](https://colliery-io.github.io/cloacina/reference/providers/)
describes each config field and the `new_rows` cursor.

```rust
constructor!(
    id = "daily_totals",
    from = "cloacina-provider-duckdb@0.2.0",
    constructor = "query_to_file",
    runtime = "native",
    config = {
        database = "/data/analytics.duckdb",
        sql = "SELECT day, sum(total) AS total FROM orders GROUP BY day",
        format = "parquet",
        path = "/data/out/daily_totals.parquet",
    },
);
```

## Objects in S3

Use `s3://` paths in the SQL (`read_parquet('s3://bucket/sales/*.parquet')`)
and in the `path` of `query_to_file`. On the first such call, the member
loads DuckDB's `httpfs` extension (from DuckDB's extension site, the mirror
in `DUCKDB_EXTENSION_REPOSITORY`, or the folder in
`DUCKDB_EXTENSION_DIRECTORY`). The credentials come from the AWS SDK chain.
`s3_region` and `s3_endpoint` (both optional) select the region and an
S3-compatible store. See the docs page for the rules.

## One process per database file

The process keeps one DuckDB database for each `database` value, until the
process ends, and each call uses its own connection to it. Calls of one process
on one file run at the same time. A second process that opens the same file
fails with DuckDB's lock error.

An agent runs each task and each poll in a worker process, and keeps an idle
worker warm. Thus two tasks that use one file at the same time fail with the
lock error. Give each task its own file, or start the agent with
`--warm-workers 0` and run the tasks one after the other.

DuckDB has no async API. Each call runs on a blocking thread, so a long query
does not stop the other members of the agent.

## Types

| DuckDB | JSON in the context |
|---|---|
| `BOOLEAN` | boolean |
| `TINYINT` to `BIGINT`, `UTINYINT` to `UBIGINT` | number |
| `HUGEINT`, `UHUGEINT` | number, or a string when the value does not fit 64 bits |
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

Another type (an `INTERVAL`, a `MAP`) fails with a message that names the
column. Cast it in the SQL, for example `CAST(col AS VARCHAR)`.

A JSON parameter binds by its own kind: a number as a number, a string as a
string, an array or an object as JSON text.

## Tests

The tests use temporary files: no service is needed. The S3 tests
(`tests/s3.rs`) run against the AWS Emulator, and pass with a SKIP line when
it is not running:

```bash
angreal aws-emulator up
eval "$(angreal aws-emulator env)"
cargo test
cd certify && cargo run
```

`certify/` is the certify harness and the consumer fixture: it packages the
provider, and runs workflows that use each member on an embedded runner,
with a runner restart between two `new_rows` fires.
