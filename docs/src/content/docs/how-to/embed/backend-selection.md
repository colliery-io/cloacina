---
title: "Configure a Database Connection URL"
description: "How to configure SQLite and PostgreSQL connection URLs for a Cloaca (Python) runner"
sidebar:
  order: 20
---

Cloaca selects its database backend from the connection URL that you give to
`DefaultRunner`. This guide gives the URL forms and the connection parameters.

> **Which backend?** For a comparison of SQLite and PostgreSQL, their
> isolation guarantees, and when to use each one, see
> [Database Backends](../../../explanation/service/database-backends/).

## Configure a SQLite URL

Cloaca uses the text after the `sqlite://` prefix as the database file path.
A bare path with no prefix also works. If the file does not exist, SQLite
makes it.

```python
import cloaca

# File in the working directory
runner = cloaca.DefaultRunner("sqlite://workflows.db")

# Relative or absolute path
runner = cloaca.DefaultRunner("sqlite://./data/workflows.db")

# In-memory (testing only)
runner = cloaca.DefaultRunner("sqlite://:memory:")
```

For `:memory:`, Cloaca makes a temporary file for each runner. Thus all the
connections in the pool share one database. Cloaca deletes the file when it
drops the runner.

### WAL mode and busy timeout are automatic

Cloaca sets `PRAGMA journal_mode=WAL` and `PRAGMA busy_timeout=30000` on each
connection in the pool. You cannot change these values with URL query
parameters. If a `sqlite://` URL has query parameters, Cloaca ignores them and
logs a warning.

## Configure a PostgreSQL URL

```python
import cloaca

# Basic connection
runner = cloaca.DefaultRunner("postgresql://user:password@localhost:5432/cloacina")

# Schema isolation (multi-tenant)
runner = cloaca.DefaultRunner.with_schema(
    "postgresql://user:password@localhost:5432/cloacina",
    "tenant_schema",
)
```

### SSL and timeouts

Cloaca gives the query parameters of a PostgreSQL URL to the PostgreSQL client
library (libpq). Thus the standard libpq connection parameters work. If the
URL has no `gssencmode` parameter, Cloaca adds `gssencmode=disable`. To use
GSSAPI encryption, set `gssencmode` in the URL.

```python
# Require SSL
runner = cloaca.DefaultRunner(
    "postgresql://user:password@host:5432/db?sslmode=require"
)

# Connection timeout
runner = cloaca.DefaultRunner(
    "postgresql://user:password@host:5432/db?connect_timeout=10"
)
```

The size of the connection pool is **not** a URL parameter. It is the
`db_pool_size` field of `DefaultRunnerConfig` (default 10). Give the
configuration to `DefaultRunner.with_config`. See
[Performance Optimization](../performance-optimization/).

## Select the URL from the environment

You can read the URL from an environment variable. Then the same code uses
SQLite on your computer and PostgreSQL in a deployment:

```python
import os
import cloaca

def create_runner():
    env = os.getenv("ENVIRONMENT", "development")
    if env == "development":
        return cloaca.DefaultRunner("sqlite://dev_workflows.db")
    if env == "testing":
        return cloaca.DefaultRunner("sqlite://:memory:")

    database_url = os.getenv("DATABASE_URL")
    if not database_url:
        raise ValueError(f"DATABASE_URL required for {env} environment")
    return cloaca.DefaultRunner(database_url)
```

## See Also

- [Database Backends](../../../explanation/service/database-backends/) - Choosing between SQLite and PostgreSQL
- [Quick Start Guide](../../../tutorials/embed/quick-start/) - Getting started with either backend
- [Multi-Tenancy Tutorial](../../../tutorials/embed/06-multi-tenancy/) - PostgreSQL multi-tenant setup
- [Performance Optimization](../performance-optimization/) - Optimize your chosen backend
- [Configuration Reference](../../../reference/python-api/configuration/) - Complete configuration options
