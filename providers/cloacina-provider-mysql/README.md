# cloacina-provider-mysql

MySQL members for cloacina workflows. The provider is **native**: it runs on
the agents of the tenant, and its grants are advisory. Its members and their
config are the members of `cloacina-provider-postgres`; the SQL is MySQL SQL,
with `?` for each parameter.

## Members

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `query` | task | `connection`, `sql`, `max_rows`, `params_key` | the parameters (optional) | `rows`, `row_count` |
| `execute` | task | `connection`, `sql`, `params_key` | the parameters (optional) | `rows_affected` |
| `query_to_file` | task | `connection`, `sql`, `format`, `path`, `params_key` | the parameters, `output_path` (both optional) | `file_path`, `row_count` |
| `rows_present` | trigger | `connection`, `sql`, `max_rows` | none | `rows`, `row_count` |
| `new_rows` | trigger | `connection`, `table`, `column`, `select`, `filter`, `start`, `max_rows`, `key` | none | `rows`, `row_count` |

The docs page [Database
Providers](https://colliery-io.github.io/cloacina/reference/providers/)
describes each config field, the `new_rows` cursor and the file output.

```rust
constructor!(
    id = "open_orders",
    from = "cloacina-provider-mysql@0.1.0",
    constructor = "query",
    runtime = "native",
    config = {
        connection = "shop",
        sql = "SELECT id, total FROM orders WHERE status = ?",
        max_rows = 1000,
    },
);
```

## Environment variables

`<CONNECTION>` is the `connection` config in upper case: `shop` reads
`MYSQL_SHOP_HOST`.

| Variable | Required | Default |
|---|---|---|
| `MYSQL_<CONNECTION>_HOST` | yes | |
| `MYSQL_<CONNECTION>_USER` | yes | |
| `MYSQL_<CONNECTION>_PASSWORD` | yes | |
| `MYSQL_<CONNECTION>_PORT` | no | `3306` |
| `MYSQL_<CONNECTION>_DATABASE` | no | the user name |
| `MYSQL_<CONNECTION>_SSLMODE` | no | `require` |
| `MYSQL_<CONNECTION>_SSLROOTCERT` | no | none |
| `MYSQL_<CONNECTION>_POOL_SIZE` | no | `4` |

With `SSLMODE=require`, the member checks the server certificate against the
Mozilla roots that the driver carries and the PEM file in `SSLROOTCERT`.

Each connection sets `time_zone = '+00:00'`, so `TIMESTAMP` values are in UTC.

## Types

MySQL does not tell the client the types of the parameters. A JSON value
binds by its own kind: a number as a number, a string as a string, `true` as
`1`, an array or an object as JSON text. The server converts it to the type
of the column.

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
| `TIME` | `[-]HH:MM:SS[.ffffff]`; it can be above 24 hours | text |
| `DATETIME` | `YYYY-MM-DDTHH:MM:SS[.ffffff]` | `Timestamp` (microseconds) |
| `TIMESTAMP` | RFC 3339 in UTC (`2026-12-03T04:05:06Z`) | `Timestamp` (microseconds, UTC) |

Another type (a spatial type) fails with a message that names the column.
Cast it in the SQL, for example `CAST(g AS CHAR)` or `ST_AsText(g)`.

## Tests

The tests need a MySQL: `angreal services up` starts one on port 13306.
`MYSQL_TEST_HOST` and `MYSQL_TEST_PORT` select another.

```bash
cargo test
cd certify && cargo run
```

`certify/` is the certify harness and the consumer fixture: it packages the
provider, and runs workflows that use each member on an embedded runner,
with a runner restart between two `new_rows` fires.
