---
title: "Back Up and Restore"
description: "Back up and restore the Cloacina database: PostgreSQL (one tenant or the full database) and SQLite."
sidebar:
  order: 35
---

Cloacina has no backup command. It keeps its state in the database, so you
use the tools of that database to back up and restore. This page gives the
commands for PostgreSQL and for SQLite.

:::caution[Warning]
Back up from a source that is idle, or from a consistent point in time. Test a
restore before you trust a backup. Some secrets are not in the database: the
bootstrap key file (`bootstrap-key` in the server's home folder) and the key
encryption key in `CLOACINA_SECRET_KEK`. Keep a copy of each in your secret
store. Without the same `CLOACINA_SECRET_KEK`, the server cannot read the
stored secrets of a restored database.
:::

## PostgreSQL

### Back up and restore the full database

1. Back up all schemas:

   ```bash
   pg_dump -h "$PGHOST" -d cloacina -Fc -f cloacina.dump
   ```

2. To restore, load the dump into the database:

   ```bash
   pg_restore -h "$PGHOST" -d cloacina --clean --if-exists cloacina.dump
   ```

### Back up and restore one tenant

Each tenant is a PostgreSQL schema with the name of the tenant. You can back
up and restore one tenant alone. The examples use the tenant `acme`.

1. Back up the schema of the tenant:

   ```bash
   pg_dump -h "$PGHOST" -d cloacina --schema=acme -f acme.sql
   ```

2. To restore, load the file:

   ```bash
   psql -h "$PGHOST" -d cloacina -f acme.sql
   ```

The schema holds the tables of the tenant: its packages, executions and
secrets. It does not hold the rows of the tenant in the global schema
`cloacina_global`: its API keys, local accounts, signing and trusted keys,
audit rows and agents. A restore of one schema does not bring these rows
back. To keep them, back up the full database. See
[Multi-Tenancy](../../../explanation/service/multi-tenancy/) for how schemas
map to tenants.

## SQLite

The daemon (`cloacinactl daemon`) and an embedded runner keep all state in one
SQLite file. Do not copy the file while a process writes to it. Use the online
backup of `sqlite3`, which is safe while the process runs.

1. Make the backup with one of these two commands:

   ```bash
   sqlite3 /var/lib/cloacina/cloacina.db ".backup '/backups/cloacina-$(date +%F).db'"
   ```

   ```bash
   sqlite3 /var/lib/cloacina/cloacina.db "VACUUM INTO '/backups/cloacina.db'"
   ```

2. To restore, stop the process.
3. Copy the backup file into place:

   ```bash
   cp /backups/cloacina-2026-06-15.db /var/lib/cloacina/cloacina.db
   ```

4. Start the process. At start it runs the migrations that the file does not
   have.

## See also

- [Recover a tenant](../configure-multi-tenant-deployment/#recover-a-tenant): recover interrupted work after a failure.
- [Production Deployment](../production-deployment/): where backups fit in the production checklist.
- [Database Backends](../../../explanation/service/database-backends/): PostgreSQL and SQLite compared.
