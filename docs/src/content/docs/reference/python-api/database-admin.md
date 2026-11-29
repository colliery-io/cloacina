---
title: "Database Admin API"
description: "Python API reference for multi-tenant database administration"
sidebar:
  order: 50
  label: "Database Admin"
reviewer: "automation"
review_date: "2025-06-08"
---

The Database Admin API gives Python bindings to provision and remove tenants in a PostgreSQL database.

The classes `DatabaseAdmin`, `TenantConfig` and `TenantCredentials` are in the pip wheel only.
The wheel has them only when its `postgres` Cargo feature is on (`crates/cloacina-python/src/lib.rs`).
The published PyPI wheel turns on both database backends, so `pip install cloaca` includes them.
A custom build for SQLite only does not have them.
The author surface inside a packaged workflow does not have them.
The constructor also refuses a URL that is not PostgreSQL.

## DatabaseAdmin

This class does the administration operations on a PostgreSQL database with many tenants.

### Constructor

```python
DatabaseAdmin(database_url: str)
```

**Parameters:**
- `database_url` (str): A PostgreSQL connection string for a user with administration privileges. The URL must start with `postgres://` or `postgresql://` and must have a database name in the path. If not, the constructor raises `RuntimeError`.

**Example:**
```python
import cloaca

admin = cloaca.DatabaseAdmin("postgresql://admin:password@localhost:5432/mydb")
```

### Methods

#### create_tenant

```python
create_tenant(config: TenantConfig) -> TenantCredentials
```

This method makes a tenant with its own schema and its own database user.

**Parameters:**
- `config` (TenantConfig): The configuration of the new tenant

**Returns:**
- `TenantCredentials`: The credentials and the connection string of the new tenant

**Raises:** `RuntimeError` with the text `Failed to create tenant: <reason>`.
Causes include missing privileges, a schema or user name that exists, a connection failure, or an incorrect schema name or user name.

**Example:**
```python
config = cloaca.TenantConfig(
    schema_name="tenant_acme",
    username="acme_user",
    password=None,  # generate a password
)

credentials = admin.create_tenant(config)
print(f"Tenant created with schema: {credentials.schema_name}")
print(f"Connection string: {credentials.connection_string}")
```

#### remove_tenant

```python
remove_tenant(schema_name: str, username: str) -> None
```

This method deletes the rows of the tenant in the admin schema.
Then it drops the schema and the database user of the tenant.
All of this occurs in one transaction.
The Rust [DatabaseAdmin reference](../../database-admin/#what-remove_tenant-does) lists the rows.
If the tenant does not exist, the method returns with no error.
If a call fails, a second call completes the removal.

**Parameters:**
- `schema_name` (str): The schema of the tenant to remove
- `username` (str): The database user name of the tenant

**Raises:** `RuntimeError` with the text `Failed to remove tenant: <reason>`.
PostgreSQL can refuse the drop, for example when the user owns objects outside the schema.
The drop also fails when a lock in the schema stays for more than 5 seconds.
In both cases, the tenant stays as it was.

**Example:**
```python
admin.remove_tenant("tenant_acme", "acme_user")
```

## TenantConfig

This object holds the configuration of a new tenant.

### Constructor

```python
TenantConfig(schema_name: str, username: str, password: str | None)
```

**Parameters:**
- `schema_name` (str): The name of the PostgreSQL schema of the tenant
- `username` (str): The database user name of the tenant
- `password` (str or None): The password of the user. This argument has no default value, so you must give it. If the value is `None` or an empty string, `create_tenant` generates a password of 32 characters

**Example:**
```python
# The administrator supplies the password
config = cloaca.TenantConfig(
    schema_name="tenant_acme",
    username="acme_user",
    password="secure_password123"
)

# create_tenant generates the password
config = cloaca.TenantConfig(
    schema_name="tenant_acme",
    username="acme_user",
    password=None,
)
```

### Attributes (read-only)

- `schema_name` (str): The schema name of the tenant
- `username` (str): The database user name of the tenant
- `password` (str): The configured password. If you asked for a generated password, the value is an empty string. `TenantCredentials` gives the generated password

## TenantCredentials

`create_tenant` returns this object. It holds the credentials and the connection string of the new tenant.

### Attributes

- `username` (str): The database user name of the tenant
- `password` (str): The database password of the tenant
- `schema_name` (str): The PostgreSQL schema name of the tenant
- `connection_string` (str): A full PostgreSQL connection string for the tenant

**Example:**
```python
credentials = admin.create_tenant(config)

# Read each value
print(f"Username: {credentials.username}")
print(f"Password: {credentials.password}")
print(f"Schema: {credentials.schema_name}")

# Use the connection string
runner = cloaca.DefaultRunner(credentials.connection_string)
```

## Usage Patterns

### Provision a tenant

```python
import cloaca

# Connect as the administrator
admin = cloaca.DatabaseAdmin("postgresql://admin:admin@localhost:5432/myapp")

# Make a tenant with a generated password
config = cloaca.TenantConfig(
    schema_name="tenant_customer123",
    username="customer123_user",
    password=""  # generate a password
)

credentials = admin.create_tenant(config)

# Keep the credentials in a safe store
```

### One runner for each tenant

```python
class TenantManager:
    def __init__(self, admin_db_url: str):
        self.admin = cloaca.DatabaseAdmin(admin_db_url)
        self.tenant_runners = {}

    def onboard_customer(self, customer_id: str) -> dict:
        """Provision a tenant for a customer"""
        config = cloaca.TenantConfig(
            schema_name=f"tenant_{customer_id}",
            username=f"{customer_id}_user",
            password=""  # generate a password
        )

        credentials = self.admin.create_tenant(config)

        # Make a runner for this tenant
        runner = cloaca.DefaultRunner(credentials.connection_string)
        self.tenant_runners[customer_id] = runner

        return {
            "tenant_id": customer_id,
            "schema": credentials.schema_name,
            "username": credentials.username,
            "connection_ready": True
        }

    def get_tenant_runner(self, customer_id: str):
        """Get the runner of a tenant"""
        return self.tenant_runners.get(customer_id)
```

## Security

### Generated passwords

If the password is `None` or empty, `create_tenant` generates a password of 32 characters.
The password uses only these characters:
- Uppercase letters (A-Z)
- Lowercase letters (a-z)
- Digits (0-9)

The password has no special characters, so it needs no encoding in a connection string.

### Privileges

`create_tenant` gives the tenant user these privileges on the schema of the tenant:
- `USAGE` and `CREATE` on the schema
- All privileges on the tables and sequences in the schema
- Default privileges on the tables and sequences that the admin user makes later in the schema

`create_tenant` gives the tenant user no privileges on the schemas of other tenants.

### Connection strings

The connection string uses the host, the port and the database of the admin connection.
`create_tenant` puts the user name and the password of the tenant into it.
The URL library percent-encodes these two values.

## Error Handling

Each admin failure raises `RuntimeError`
(see [Exceptions](../exceptions/)):

```python
try:
    credentials = admin.create_tenant(config)
except RuntimeError as e:
    print(f"Failed to create tenant: {e}")
    # Usual causes:
    # - The admin user does not have the necessary privileges
    # - The schema or the user name exists
    # - The connection to the database failed
```

## See Also

- [Multi-Tenancy Guide](../../../explanation/service/multi-tenancy/)
- [Multi-Tenant Setup](../../../how-to/service/multi-tenant-setup/)
- [Rust Database Admin API](../../database-admin/)
- [Tutorial: Multi-Tenancy](../../../tutorials/embed/06-multi-tenancy/)
