### Fixed

- **A pool of a tenant schema that does not exist gives no connection, in
  each process** (CLOACINA-T-1686). PostgreSQL accepts
  `SET search_path TO <schema>, public` for a schema that does not exist, or
  that the role cannot use, and then finds each table in `public`. Only the
  server checked for this. An embedded runner (`DefaultRunner::with_schema`,
  Rust and Python) whose schema was removed while it ran took a new
  execution and wrote it to `public`, when its database user could reach
  `public`. With a database user of one tenant, each call failed with
  `permission denied for table ...`.
  - **Changed behavior:** the check of the search path
    (`set_strict_search_path`) is on by default in the `cloacina` crate. Each
    checkout of a pool with a tenant schema reads `current_schema()`: one
    more round trip. When the schema is not first in the path, the checkout
    is an error: `search_path setup failed for tenant '<schema>': the schema
    '<schema>' does not exist, or this role cannot use it`. The runner stays
    up and does no work in the database until the schema is back.
    `set_strict_search_path(false)` turns the check off.
  - `cloacinactl admin cleanup-events --tenant <name>` ends with that error
    for a tenant whose schema is gone and whose server role is still there.
    PostgreSQL refused its statement on the table of `public` before.
  - `Database::setup_schema`, which the start of such a runner calls, returns
    an error when the database user cannot use the schema. It ran its
    migration step on the tables of `public` before.
  - A schema name with capital letters passes the check, and
    `Database::tenant_schema_exists` finds it: PostgreSQL holds the name in
    lower case.
