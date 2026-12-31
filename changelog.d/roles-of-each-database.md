### Changed (breaking)

- **Three functions of the crate `cloacina` take or ask for the name of the
  database** (CLOACINA-T-1714). `cloacina::database::build_role_name` and
  `server_role_name` have a second parameter: the database, as
  `current_database()` gives it. `open_tenant_database` is now `async`: it
  connects one time to ask for that name. To get the name, call the new
  `Database::database_name()`. `cloaca` does not change.

### Added

- **The start of the server names each membership in a role of 0.15**
  (CLOACINA-T-1714): a warning for each database role that is a member of
  `<tenant>$build` or `<tenant>$server`. `DatabaseAdmin::list_old_role_members`
  gives the same list.

### Security

- **Two Cloacina databases on one PostgreSQL server have their own build and
  server roles** (CLOACINA-T-1714). A PostgreSQL role belongs to the server,
  and `public$build` and `public$server` were the same roles for each database.
  So the build login of one deployment opened the build tables of the other, a
  build of one deployment changed the password of the other, and a second
  deployment with its own admin user did not start. The names now hold the
  database: `acme$build$cloacina_staging`, `public$server$cloacina_staging`. A
  name that is longer than 63 bytes, or a database name with a character other
  than `a-z`, `0-9`, `_` and `-`, gives a name with a hash. The log of the
  server shows each name when it makes the role.
  - After a rename of a database, or on a copy of it, the next start of the
    server makes the roles of the new name and takes the rights of the roles of
    the other name away in that database.
  - The old roles stay in this release, with their rights: see the upgrade
    notes. The user of a tenant (`acme`) does not change, so a tenant name is
    still free one time only on a PostgreSQL server.

### Upgrade notes

- **New database roles for each tenant** (CLOACINA-T-1714). The first start
  makes `<tenant>$build$<database>` and `<tenant>$server$<database>` for each
  tenant and for `public`. No schema migration runs. A server of 0.15 beside
  the new one keeps working, and you can go back to 0.15: the old roles
  `<tenant>$build` and `<tenant>$server` stay with their rights. The next minor
  release removes them. When a server of 0.15 deletes a tenant, the two new
  roles of the tenant stay, with no right. The next tenant of that name in that
  database takes them. Do these steps:
  1. Before the upgrade, find the names of the old roles in `pg_hba.conf` and
     in the user list of a connection pooler. For each build login there, add
     the new name. The server role does not log in.
  2. Do you run a compiler with the login `<tenant>$build` yourself? It works
     with this release. Before the next minor release, set a password on the new
     build role and change the database URL of the compiler.
  3. Find each role that is a member of an old role. The start of the server
     logs a warning for each one. The new roles do not get these memberships:
     grant the new role where you need it. A new role with a hash in its name
     can show in this list and in the list of step 4. The log of the server
     names each new role.

     ```sql
     SELECT r.rolname AS old_role, m.rolname AS member
     FROM pg_auth_members a
     JOIN pg_roles r ON r.oid = a.roleid
     JOIN pg_roles m ON m.oid = a.member
     WHERE (r.rolname ~ '^[^$]+\$(build|server)$'
            OR (length(r.rolname) = 63
                AND r.rolname ~ '^[^$]+\$(build|server)\$[0-9a-f]{16}$'))
       AND m.rolname <> current_user;
     ```

  4. After the first start, find each right that somebody gave to an old role
     by hand. Run this in each Cloacina database. It shows the rights that an
     old role has and the new role does not have:

     ```sql
     WITH rights AS (
       SELECT c.oid::regclass::text AS object, a.grantee, a.privilege_type
       FROM pg_class c, aclexplode(c.relacl) a
       UNION ALL
       SELECT 'schema ' || n.nspname, a.grantee, a.privilege_type
       FROM pg_namespace n, aclexplode(n.nspacl) a
       UNION ALL
       SELECT 'function ' || p.oid::regprocedure::text, a.grantee, a.privilege_type
       FROM pg_proc p, aclexplode(p.proacl) a
       UNION ALL
       SELECT 'database ' || d.datname, a.grantee, a.privilege_type
       FROM pg_database d, aclexplode(d.datacl) a
       WHERE d.datname = current_database()
     )
     SELECT o.rolname AS old_role, r.object, r.privilege_type
     FROM rights r
     JOIN pg_roles o ON o.oid = r.grantee
     WHERE (o.rolname ~ '^[^$]+\$(build|server)$'
            OR (length(o.rolname) = 63
                AND o.rolname ~ '^[^$]+\$(build|server)\$[0-9a-f]{16}$'))
       AND NOT EXISTS (
         SELECT 1
         FROM rights n
         JOIN pg_roles w ON w.oid = n.grantee
         WHERE n.object = r.object
           AND n.privilege_type = r.privilege_type
           AND w.oid <> o.oid
           AND starts_with(w.rolname, split_part(o.rolname, '$', 1) || '$'
                                      || split_part(o.rolname, '$', 2) || '$'))
     ORDER BY 1, 2, 3;
     ```

  5. **The old build login still opens each Cloacina database of the PostgreSQL
     server until the next minor release.** To close it now, finish the upgrade
     of each server that uses the PostgreSQL server first. After this step, a
     server of 0.15 does not work on the database: do it only when you do not go
     back. Move the compilers of step 2 first. Then run this in each Cloacina
     database, as the database user of the server. It takes the rights of the old
     roles away and drops each old role that no other database uses:

     ```sql
     DO $$
     DECLARE
       tenant name;
       old_role text;
     BEGIN
       FOR tenant, old_role IN
         SELECT n.nspname, o.name
         FROM pg_namespace n
         JOIN pg_class c ON c.relnamespace = n.oid
           AND c.relname = '__diesel_schema_migrations'
         CROSS JOIN (VALUES ('build', 40), ('server', 39)) AS k(kind, keep)
         CROSS JOIN LATERAL (SELECT CASE
           WHEN length(n.nspname) + 1 + length(k.kind) <= 63
             THEN n.nspname || '$' || k.kind
           ELSE left(n.nspname, k.keep) || '$' || k.kind || '$'
             || left(encode(sha256(convert_to(n.nspname, 'UTF8')), 'hex'), 16)
           END AS name) o
         JOIN pg_roles r ON r.rolname = o.name
       LOOP
         EXECUTE format('REVOKE ALL ON ALL TABLES IN SCHEMA %I FROM %I', tenant, old_role);
         EXECUTE format('REVOKE ALL ON ALL SEQUENCES IN SCHEMA %I FROM %I', tenant, old_role);
         EXECUTE format('REVOKE ALL ON SCHEMA %I FROM %I', tenant, old_role);
         BEGIN
           EXECUTE format('DROP ROLE %I', old_role);
         EXCEPTION
           WHEN dependent_objects_still_exist OR insufficient_privilege THEN
             RAISE NOTICE 'the role % stays: %', old_role, SQLERRM;
         END;
       END LOOP;
     END $$;
     ```

     A role stays when a different database uses it, or when a different
     database user made it. In the first case, the statement in the last
     database drops it. In the second case, drop it as the user that made it or
     as a superuser.
  6. After a rename of a database, set each build password again that you set by
     hand: the build role is a new one.
- **Use `cloacinactl` of the release of the server for
  `admin cleanup-events --tenant`** (CLOACINA-T-1714). The command takes the
  server role of the tenant, and the two releases have different names for it.
