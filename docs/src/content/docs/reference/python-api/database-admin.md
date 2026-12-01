---
title: "Database Admin API"
description: "Python API reference for multi-tenant database administration"
sidebar:
  order: 50
  label: "Database Admin"
reviewer: "automation"
review_date: "2025-06-08"
---

The Database Admin API gives Python bindings to provision and remove tenants
in a PostgreSQL database. The Rust [DatabaseAdmin reference](../../database-admin/)
tells what each call does to the database, which privileges it gives, and
which privileges the admin user needs.

The classes `DatabaseAdmin`, `TenantConfig` and `TenantCredentials` are in
the pip wheel only, when its `postgres` Cargo feature is on. The published
PyPI wheel turns it on; no `cloaca[postgres]` extra exists. A packaged
workflow does not have them.

## DatabaseAdmin

`DatabaseAdmin(database_url: str)`

`database_url` is a PostgreSQL connection string for a user with
admin privileges. The URL must start with `postgres://` or
`postgresql://` and must have a database name in the path. If not, the
constructor raises `RuntimeError`. The constructor does **not** accept
`connection_timeout`, `command_timeout` or `enable_ssl`: put the connection
options in the URL.

### `create_tenant(config: TenantConfig) -> TenantCredentials`

Makes a tenant with its own schema and its own database user.
**Raises:** `RuntimeError` with the text `Failed to create tenant: <reason>`.
Causes include missing privileges, a tenant that exists, a connection
failure, or an incorrect name.

### `remove_tenant(schema_name: str, username: str) -> None`

Deletes the rows of the tenant in the admin schema, then drops the schema and
the database user of the tenant, in one transaction. The Rust reference
[lists the rows](../../database-admin/#what-remove_tenant-does). If the
tenant does not exist, the method returns with no error. If a call fails, a
second call completes the removal.

**Raises:** `RuntimeError` with the text `Failed to remove tenant: <reason>`.
PostgreSQL can refuse the drop, for example when the user owns objects
outside the schema. The drop also fails when a lock in the schema stays for
more than 5 seconds. In both cases, the tenant stays as it was.

## TenantConfig

`TenantConfig(schema_name: str, username: str, password: str | None)`

- `schema_name`: the PostgreSQL schema of the tenant.
- `username`: the database user name of the tenant.
- `password`: the password of the user. The argument has no default value,
  so you must give it. If the value is `None` or an empty string,
  `create_tenant` generates a password of 32 characters.

You cannot change the attributes. For a generated password, `password` is an
empty string: `TenantCredentials` gives the generated password.

## TenantCredentials

`create_tenant` returns this object, with the attributes `username`,
`password`, `schema_name` and `connection_string`. The connection string uses the host, the
port and the database of the admin connection, with the percent-encoded user
name and password of the tenant.

## See also

- [Multi-Tenancy Guide](../../../explanation/service/multi-tenancy/)
- [Multi-Tenant Setup](../../../how-to/embed/multi-tenant-setup/)
- [Tutorial: Multi-Tenancy](../../../tutorials/embed/06-multi-tenancy/)
