### Fixed

- **A tenant whose roles are left from a dropped database is refused with the
  cause and the fix** (CLOACINA-T-1663). PostgreSQL roles belong to the server,
  so `DROP DATABASE` leaves the roles of each tenant. On a new database, the
  create of such a tenant answered `tenant 'acme' already exists`, and no such
  tenant was there. The message now says that the database user exists, whether
  a database of the server uses it, and how to remove it: delete the tenant,
  then create it again.
  - **Changed behavior:** in this case `POST /v1/tenants` answers 400
    `tenant_creation_failed`, not 409 `tenant_exists`, and
    `DatabaseAdmin::create_tenant` returns `AdminError::InvalidConfig`, not
    `AdminError::TenantExists`. A tenant that exists gets the same answer as
    before.
