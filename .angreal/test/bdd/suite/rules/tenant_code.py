"""Rules of the chapter "tenant_code" (CLOACINA-T-1079, CLOACINA-A-0019).

Two claims of the ADR can be judged on every pass from the database alone,
with no pod log: what each tenant's build role may touch, and what each
tenant's server role may touch. The other claims are judged by the scenarios
of `features/tenant_code/`, which read pod logs and run packages.

Both read Postgres's own catalogue as the admin: `pg_roles`, `pg_class` and
`has_table_privilege`. No query reads a row of a tenant.

Which role a server connection uses is not judged here. A tenant pool logs in
as the admin user and takes its server role with `SET ROLE` at each
checkout (CLOACINA-T-1080), and `pg_stat_activity` shows only the login user.
"""

from __future__ import annotations

from ..engine import broken, holds, unknown
from . import _shared

CHAPTER = "tenant_code"

# The tables a tenant's build role holds rights on (running-the-compiler.md, "The
# build role of a tenant"; `BUILD_ROLE_GRANTS` in `database/admin.rs`),
# all in the tenant's own schema. The last two are read by the compiler's
# schema check at start (CLOACINA-T-1087).
BUILD_TABLES = ("package_artifacts", "package_providers", "workflow_packages", "workflow_registry",
                "__diesel_schema_migrations", "cloacina_schema_release")

_TABLE_KINDS = "c.relkind IN ('r', 'p', 'v', 'm')"
_NOT_CATALOGUE = ("n.nspname NOT IN ('pg_catalog', 'information_schema') "
                  "AND n.nspname NOT LIKE 'pg_toast%'")
_ANY_RIGHT = "'SELECT, INSERT, UPDATE, DELETE, TRUNCATE'"

# The roles of a tenant hold the database in their name (CLOACINA-A-0030):
# `<tenant>$build$<database>`. `split_part` gives the tenant. The queries take
# the roles of this database only. A name past 63 bytes has a hash in place of
# the database, so it is not in the rows; the names of the suite are short.
# The roles of 0.15, with no database, are not in the rows.

# Each table that a build role has any right on.
BUILD_ROLE_REACH_SQL = (
    "SELECT r.rolname AS role, split_part(r.rolname, '$', 1) AS tenant, "
    "n.nspname AS schema, c.relname AS name "
    "FROM pg_roles r CROSS JOIN pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace "
    "WHERE r.rolname = split_part(r.rolname, '$', 1) || '$build$' || current_database() "
    f"AND {_TABLE_KINDS} AND {_NOT_CATALOGUE} "
    f"AND has_table_privilege(r.oid, c.oid, {_ANY_RIGHT}) "
    "ORDER BY 1, 3, 4"
)

# The server role of each tenant schema (CLOACINA-T-1080, `server_role_name`):
# how many tables of each schema it has a right on.
TENANT_ROLE_REACH_SQL = (
    "SELECT r.rolname AS role, own.nspname AS tenant, n.nspname AS schema, count(*) AS tables "
    "FROM pg_roles r JOIN pg_namespace own ON own.nspname || '$server$' || current_database() = r.rolname "
    "CROSS JOIN pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace "
    f"WHERE {_TABLE_KINDS} AND {_NOT_CATALOGUE} "
    f"AND has_table_privilege(r.oid, c.oid, {_ANY_RIGHT}) "
    "GROUP BY 1, 2, 3 ORDER BY 1, 3"
)


def build_role_faults(rows):
    """What is wrong in the rows of BUILD_ROLE_REACH_SQL: a right outside the
    role's own schema, or on a table of its schema that a build does not
    need. Names only."""
    faults = []
    for row in rows:
        tenant, schema, name = row.get("tenant"), row.get("schema"), row.get("name")
        if schema != tenant:
            faults.append(f"{row.get('role')} has a right on {schema}.{name}, outside its tenant")
        elif name not in BUILD_TABLES:
            faults.append(f"{row.get('role')} has a right on {schema}.{name}, which a build does not need")
    return faults


def register(registry):
    registry.need_admin_db("build_role_reach", BUILD_ROLE_REACH_SQL)
    registry.need_admin_db("tenant_role_reach", TENANT_ROLE_REACH_SQL)

    @registry.rule("tenant_code.build_role_reach", "tenants.code_build_role", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each tenant's build role has rights on its own build tables and on "
                         "nothing else: no other schema, no table of public's server data")
    def build_role_reach(snapshot):
        rows = snapshot.db(None, "build_role_reach")
        faults = build_role_faults(rows)
        roles = sorted({row.get("role") for row in rows})
        without = [tenant for tenant in _shared.workload_tenants(snapshot)
                   if not any(row.get("tenant") == tenant and row.get("schema") == tenant
                              and row.get("name") == "workflow_packages" for row in rows)]
        if faults:
            return broken(f"{len(faults)} rights of build roles outside their build tables", faults)
        if without:
            # A tenant with no build role, or one that cannot read its own
            # packages, has a compiler that the server did not make.
            return unknown("no build role that reads its own packages for: " + ", ".join(without))
        return holds(f"{len(roles)} build roles, each with rights on its own build tables only: "
                     + ", ".join(roles))

    @registry.rule("tenant_code.tenant_pool_role", "tenants.code_pool_role", CHAPTER,
                   tolerates=("postgres_away", "restart_server"),
                   about="each tenant has a server role that reaches its own schema, and that "
                         "role has no right on another tenant's schema")
    def tenant_pool_role(snapshot):
        reach = snapshot.db(None, "tenant_role_reach")
        tenants = _shared.workload_tenants(snapshot)
        named = {row.get("tenant") for row in reach}
        faults = []
        for row in reach:
            schema = row.get("schema")
            if schema not in (row.get("tenant"), "public") and schema in named:
                faults.append(f"the role {row.get('role')} has rights on {row.get('tables')} "
                              f"table(s) of the tenant {schema}")
        without = [tenant for tenant in tenants
                   if not any(row.get("tenant") == tenant and row.get("schema") == tenant
                              for row in reach)]
        for tenant in without:
            faults.append(f"no server role with rights on the schema {tenant}")
        if faults:
            return broken(f"{len(faults)} faults of the tenant roles", faults)
        return holds("each tenant's server role reaches its own schema only: "
                     + ", ".join(sorted({row.get("role") for row in reach if row.get("tenant") in tenants})))
