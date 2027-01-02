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
stored secrets of a restored database, and it makes new
[builder keys](../security/manage-builder-keys/#restore-a-database).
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

### Restore on a new PostgreSQL server

A dump does not hold PostgreSQL roles: they belong to the server, not to the
database. Each tenant has a user (`acme`), a build role
(`"acme$build$cloacina"` in the database `cloacina`) and a server role
(`"acme$server$cloacina"`). On a new server, `pg_restore` restores all
tables and rows. It then shows one error for each grant, such as
`role "acme$server$cloacina" does not exist`, and ends with exit code 1.

To restore with no error, copy the roles first:

1. On the old server, write the roles to a file. This command reads the
   password hashes, so it needs a superuser:

   ```bash
   pg_dumpall -h "$OLD_PGHOST" --roles-only -f roles.sql
   ```

2. Examine `roles.sql`. It holds each role of the old server with its password
   hash, the admin user too. Remove the roles that the new server must not
   get. Keep the file as secret as a password.
3. On the new server, load the roles, then the dump:

   ```bash
   psql -h "$PGHOST" -d postgres -f roles.sql
   pg_restore -h "$PGHOST" -d cloacina --clean --if-exists cloacina.dump
   ```

If you have no copy of the roles, restore the dump and start the server. At
start, the server makes the build role and the server role of each tenant, with
their grants. It does not make the tenant user. Only a program that connects to
the database as the tenant needs that user. To make it, run
`cloacinactl tenant create acme`: the command keeps the tables of the tenant,
and gives the user a new password.

Restore a copy of a deployment, for example for staging, on a PostgreSQL server
of its own. On the server of the original, the two databases share the user of
each tenant. The build login of the original also opens the build tables of the
copy until a server starts on the copy. See
[One PostgreSQL server for each deployment](../../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).

### Take the tenant namespaces back

With the Kubernetes fleet actuator, each tenant namespace has the label
`cloacina.deployment`, which names the database. The label has the system
identifier of the PostgreSQL cluster and the OID of the database. A restored
database has a new value when you make a new database or a new PostgreSQL
server for it, and after `pg_upgrade`. A restore into the same database keeps
the value.

With a new value, the server does not know if the old deployment still runs.
So it changes nothing in the namespaces. The agents that run continue, but the
server does not scale them and starts no builds. The server logs the reason
and the command, and each pool shows them in `problems`.

1. Stop each server that uses the old database.
2. Read the reason. It gives the old value and the new value:

   ```bash
   cloacinactl tenant pool get public default
   ```

3. Put the new value on all the namespaces of the deployment:

   ```bash
   kubectl label namespace -l cloacina.deployment=<old value> \
     cloacina.deployment=<new value> --overwrite
   ```

The server uses the namespaces at its next pass. It does not need a restart,
and the agents do not restart.

Do not do this for a copy, for example for staging, while the original runs.
Give the copy its own prefix. See
[Two deployments in one cluster](../deploying-to-kubernetes/#two-deployments-in-one-cluster).

### Drop a database

If you drop a database and do not restore it, its roles stay on the PostgreSQL
server. See
[Remove the roles of a dropped database](../decommission-a-tenant/#remove-the-roles-of-a-dropped-database).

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

If you deleted the tenant, the delete dropped its roles too. `psql` then
shows one error for each grant and restores the tables. The server makes the build role
and the server role again when it opens the tenant. To make the tenant user,
run `cloacinactl tenant create acme`.

The schema holds the tables of the tenant: its packages, executions and
secrets. The global schema `cloacina_global` holds the other rows of the
tenant: its API keys, local accounts, signing and trusted keys,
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
