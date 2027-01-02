/*
 *  Copyright 2025-2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The roles of a tenant belong to the PostgreSQL server, not to one
//! database (CLOACINA-T-1663). A dropped database leaves them. The names of
//! the build role and the server role hold the database, so two databases of
//! one server share none of them (CLOACINA-T-1714, CLOACINA-A-0030). These
//! tests make databases of their own.

#![cfg(feature = "postgres")]

use cloacina::database::{
    AdminError, Database, DatabaseAdmin, OldRoleMember, TenantConfig, build_role_name,
    open_tenant_database, server_role_name,
};
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use serial_test::serial;

use crate::fixtures::postgres_test_url;

fn new_name(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

/// A database of one test. It goes with its value, and so do the roles that
/// only it uses.
struct OwnDatabase {
    name: String,
}

impl OwnDatabase {
    fn new() -> Self {
        Self::named(&new_name("t1663_db"))
    }

    fn named(name: &str) -> Self {
        server_sql(&format!("CREATE DATABASE \"{name}\""));
        Self {
            name: name.to_string(),
        }
    }

    /// The URL of the database, for the user of the tests.
    fn url(&self) -> String {
        let mut url = url::Url::parse(&postgres_test_url()).expect("the test URL parses");
        url.set_path(&self.name);
        url.to_string()
    }

    fn admin(&self) -> DatabaseAdmin {
        DatabaseAdmin::new(Database::new(&self.url(), "cloacina", 1))
    }

    /// `DROP DATABASE`, which leaves the roles.
    fn drop_database(&self) {
        server_sql(&format!("DROP DATABASE \"{}\" WITH (FORCE)", self.name));
    }

    fn connect(&self) -> PgConnection {
        PgConnection::establish(&self.url()).expect("connect to the own database")
    }

    /// The roles, other than the user of the tests, that have a right in the
    /// database.
    fn roles(&self) -> Vec<String> {
        let mut roles = names(
            &mut self.connect(),
            "SELECT DISTINCT r.rolname::text AS name FROM pg_shdepend s \
             JOIN pg_roles r ON r.oid = s.refobjid \
             JOIN pg_database d ON d.oid = s.dbid \
             WHERE s.refclassid = 'pg_authid'::regclass AND d.datname = current_database() \
               AND r.rolname <> current_user",
        );
        roles.sort();
        roles
    }
}

impl Drop for OwnDatabase {
    fn drop(&mut self) {
        let roles = self.roles();
        self.drop_database();
        for role in roles {
            // A role that a different database uses stays: PostgreSQL refuses.
            let _ = try_server_sql(&format!("DROP ROLE IF EXISTS \"{role}\""));
        }
    }
}

#[derive(QueryableByName)]
struct Name {
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
}

fn names(conn: &mut PgConnection, sql: &str) -> Vec<String> {
    diesel::sql_query(sql)
        .load::<Name>(conn)
        .expect(sql)
        .into_iter()
        .map(|row| row.name)
        .collect()
}

fn try_server_sql(sql: &str) -> QueryResult<()> {
    PgConnection::establish(&postgres_test_url())
        .expect("connect")
        .batch_execute(sql)
}

/// The roles of the server whose name holds `part`.
fn roles_with(part: &str) -> Vec<String> {
    names(
        &mut PgConnection::establish(&postgres_test_url()).expect("connect"),
        &format!(
            "SELECT rolname::text AS name FROM pg_roles \
             WHERE strpos(rolname, '{part}') > 0 ORDER BY rolname"
        ),
    )
}

/// Reads the build table of `schema` in `database` as `login`. The outer
/// result is the login.
fn read_as(
    database: &OwnDatabase,
    schema: &str,
    role: &str,
    password: &str,
) -> Result<Result<(), String>, String> {
    let url = cloacina::database::connection::inject_credentials(&database.url(), role, password)
        .expect("the URL of the login");
    let mut conn = PgConnection::establish(&url).map_err(|_| "no login".to_string())?;
    Ok(conn
        .batch_execute(&format!("SELECT count(*) FROM {schema}.workflow_packages"))
        .map_err(|e| e.to_string()))
}

/// A name that is short enough for the plain form of a role name.
fn short_name(prefix: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}_{}", &id[..12])
}

fn server_sql(sql: &str) {
    try_server_sql(sql).expect("server sql");
}

fn config(tenant: &str) -> TenantConfig {
    TenantConfig {
        schema_name: tenant.to_string(),
        username: tenant.to_string(),
        password: String::new(),
    }
}

/// The outcome of a create, with no credentials in it.
async fn create(admin: &DatabaseAdmin, tenant: &str) -> Result<(), AdminError> {
    admin.create_tenant(config(tenant)).await.map(|_| ())
}

/// A tenant is made, its database is dropped, and the tenant is made again.
/// The first try says that the user is left and how to remove it. The removal
/// of the tenant drops the roles, and the second try makes the tenant.
#[tokio::test]
#[serial]
async fn a_tenant_of_a_dropped_database_is_made_again() {
    let tenant = new_name("t1663_again");
    let old = OwnDatabase::new();
    create(&old.admin(), &tenant)
        .await
        .expect("the first create");
    old.drop_database();
    server_sql(&format!("CREATE DATABASE \"{}\"", old.name));
    let new = old;
    let admin = new.admin();
    let refused = create(&admin, &tenant).await;
    let removed = admin.remove_tenant(&tenant, &tenant).await;
    let made = create(&admin, &tenant).await;
    let exists = create(&admin, &tenant).await;
    let cleaned = admin.remove_tenant(&tenant, &tenant).await;

    let Err(AdminError::InvalidConfig { message }) = refused else {
        panic!("the create does not name the cause: {refused:?}");
    };
    assert!(message.contains("No database uses it"), "{message}");
    assert!(
        message.contains(&format!("remove the tenant '{tenant}' to drop its roles")),
        "{message}"
    );
    removed.expect("the removal drops the roles that were left");
    made.expect("the tenant is made again");
    assert!(
        matches!(&exists, Err(AdminError::TenantExists { name }) if *name == tenant),
        "{exists:?}"
    );
    cleaned.expect("clean up");
}

/// Two databases of one server. The user of a tenant of the first database is
/// refused in the second one, and a removal in the second one does not drop
/// it.
#[tokio::test]
#[serial]
async fn the_user_of_a_different_database_is_not_taken_over() {
    let tenant = new_name("t1663_used");
    let first = OwnDatabase::new();
    let second = OwnDatabase::new();
    create(&first.admin(), &tenant).await.expect("create");

    let refused = create(&second.admin(), &tenant).await;
    let removed = second.admin().remove_tenant(&tenant, &tenant).await;
    let still_there = create(&first.admin(), &tenant).await;
    let cleaned = first.admin().remove_tenant(&tenant, &tenant).await;

    let Err(AdminError::InvalidConfig { message }) = refused else {
        panic!("the create does not name the cause: {refused:?}");
    };
    assert!(
        message.contains("A database of the server uses it: choose a different name"),
        "{message}"
    );
    let removal = removed.expect_err("PostgreSQL refuses to drop a user that has rights");
    assert!(
        removal.to_string().contains("cannot be dropped"),
        "{removal}"
    );
    assert!(
        matches!(&still_there, Err(AdminError::TenantExists { .. })),
        "{still_there:?}"
    );
    cleaned.expect("clean up");
}

/// Two deployments on one PostgreSQL server, each with a user of its own that
/// is no superuser. Each makes the roles of `public` and of the schema `acme`,
/// and sets a build password. No login opens the build tables of the other
/// database, and no password changes.
#[tokio::test]
#[serial]
async fn two_deployments_share_no_role() {
    let deployments = [short_name("t1714_a"), short_name("t1714_b")].map(|name| {
        let user = format!("{name}_admin");
        server_sql(&format!(
            "CREATE ROLE {user} LOGIN CREATEROLE NOSUPERUSER PASSWORD 'scratch-t1714'"
        ));
        let database = OwnDatabase::named(&name);
        server_sql(&format!("ALTER DATABASE {name} OWNER TO {user}"));
        (user, database)
    });

    let mut logins = Vec::new();
    for (user, database) in &deployments {
        let url = cloacina::database::connection::inject_credentials(
            &database.url(),
            user,
            "scratch-t1714",
        )
        .expect("url");
        let pool = Database::new(&url, "cloacina", 1);
        let admin = DatabaseAdmin::new(pool.clone());
        // The database user of a tenant is of the whole server (point 8 of
        // the ADR), so the two tenants with one schema name have two users.
        admin.migrate_public_schema().await.expect("public");
        admin.ensure_build_role("public").await.expect("build role");
        admin
            .ensure_server_role("public")
            .await
            .expect("server role");
        admin
            .create_tenant(TenantConfig {
                schema_name: "acme".to_string(),
                username: format!("{user}_acme"),
                password: String::new(),
            })
            .await
            .expect("create the tenant");
        for schema in ["public", "acme"] {
            let login = admin
                .issue_build_password(schema)
                .await
                .expect("build password");
            logins.push((database, schema, login));
        }
        pool.close();
    }

    let mut outcomes = Vec::new();
    for (home, schema, login) in &logins {
        for (_, database) in &deployments {
            outcomes.push((
                home.name == database.name,
                login.role.clone(),
                read_as(database, schema, &login.role, &login.password),
            ));
        }
    }
    drop(logins);
    for (user, database) in deployments {
        drop(database);
        server_sql(&format!("DROP ROLE IF EXISTS {user}"));
    }

    for (own, role, outcome) in outcomes {
        let read = outcome.unwrap_or_else(|e| panic!("{role}: {e}"));
        if own {
            read.unwrap_or_else(|e| panic!("{role} on its own database: {e}"));
        } else {
            let refused = read.expect_err("a build login opens a different database");
            assert!(refused.contains("permission denied"), "{role}: {refused}");
        }
    }
}

/// A copy of a database (`CREATE DATABASE ... TEMPLATE`) brings the rights of
/// the roles of the original. A start on the copy takes them away there. The
/// original keeps its roles, its rights and its password.
#[tokio::test]
#[serial]
async fn a_copied_database_takes_the_rights_of_the_other_roles_away() {
    let tenant = short_name("t1714_copy");
    let original = OwnDatabase::named(&short_name("t1714_db"));
    create(&original.admin(), &tenant).await.expect("create");
    let login = original
        .admin()
        .issue_build_password(&tenant)
        .await
        .expect("build password");
    // A right that an operator gave by hand goes too.
    original
        .connect()
        .batch_execute(&format!(
            "CREATE SEQUENCE public.t1714_seq; \
             GRANT USAGE ON SEQUENCE public.t1714_seq TO \"{}\"",
            login.role
        ))
        .expect("grant by hand");

    let copy_name = short_name("t1714_copied");
    server_sql(&format!(
        "CREATE DATABASE {copy_name} TEMPLATE {}",
        original.name
    ));
    let copy = OwnDatabase { name: copy_name };
    let before = read_as(&copy, &tenant, &login.role, &login.password);
    let started = copy.admin().migrate_tenant_schema(&tenant).await;
    let after = read_as(&copy, &tenant, &login.role, &login.password);
    let at_home = read_as(&original, &tenant, &login.role, &login.password);
    let roles = copy.roles();
    let copy_pool = open_tenant_database(&copy.url(), &tenant, 1)
        .await
        .expect("the pool of the copy");
    let copy_opens = copy_pool.get_postgres_connection().await.map(|_| ());
    copy_pool.close();

    // The original starts again, and nothing of the copy changes there.
    let again = original.admin().migrate_tenant_schema(&tenant).await;
    let original_roles = original.roles();

    let expected = |database: &OwnDatabase| {
        vec![
            tenant.clone(),
            build_role_name(&tenant, &database.name),
            server_role_name(&tenant, &database.name),
        ]
    };
    before
        .expect("the login opens the copy")
        .expect("before a start on the copy, the login of the original reads it");
    started.expect("the start on the copy");
    let refused = after
        .expect("the login opens the copy")
        .expect_err("after the start, the login of the original reads nothing");
    assert!(refused.contains("permission denied"), "{refused}");
    at_home
        .expect("the password stays")
        .expect("the original keeps its rights");
    copy_opens.expect("the copy uses its own server role");
    assert_eq!(roles, expected(&copy));
    again.expect("a second start on the original");
    assert_eq!(original_roles, expected(&original));
}

/// A database that gets a new name: the next start makes the roles of that
/// name and drops the roles of the name before.
#[tokio::test]
#[serial]
async fn a_renamed_database_gets_new_roles_and_drops_the_others() {
    let tenant = short_name("t1714_rename");
    let mut database = OwnDatabase::named(&short_name("t1714_db"));
    create(&database.admin(), &tenant).await.expect("create");
    let first_name = database.name.clone();
    // A right on the database itself moves with the rename.
    server_sql(&format!(
        "GRANT CONNECT ON DATABASE {first_name} TO \"{}\"",
        build_role_name(&tenant, &first_name)
    ));

    // An upper case letter and a space: the name of the role has a hash.
    let second_name = short_name("T1714 Renamed");
    server_sql(&format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = '{first_name}'"
    ));
    server_sql(&format!(
        "ALTER DATABASE {first_name} RENAME TO \"{second_name}\""
    ));
    database.name = second_name.clone();
    let started = database.admin().migrate_tenant_schema(&tenant).await;
    let roles = roles_with(&tenant);
    let pool = open_tenant_database(&database.url(), &tenant, 1)
        .await
        .expect("the pool");
    let opens = pool.get_postgres_connection().await.map(|_| ());
    pool.close();

    started.expect("the start after the rename");
    assert_eq!(
        roles,
        [
            tenant.clone(),
            build_role_name(&tenant, &second_name),
            server_role_name(&tenant, &second_name),
        ],
        "the roles of the first name are dropped"
    );
    opens.expect("the pool opens after the rename");
}

/// The roles that 0.15 made, with no database in the name. A start of this
/// release leaves them with their rights. A tenant delete drops them, and a
/// different database that uses one does not make the delete fail.
#[tokio::test]
#[serial]
async fn the_roles_of_the_release_before_stay_until_the_tenant_goes() {
    let tenant = short_name("t1714_old");
    let first = OwnDatabase::named(&short_name("t1714_db"));
    let second = OwnDatabase::named(&short_name("t1714_db"));
    let admin = first.admin();
    create(&admin, &tenant).await.expect("create");
    let build = format!("{tenant}$build");
    let server = format!("{tenant}$server");
    let member = short_name("t1714_member");
    server_sql(&format!(
        "CREATE ROLE \"{build}\" LOGIN NOINHERIT; CREATE ROLE \"{server}\" NOLOGIN NOINHERIT; \
         CREATE ROLE {member} NOLOGIN; GRANT \"{server}\" TO {member}, CURRENT_USER"
    ));
    first
        .connect()
        .batch_execute(&format!(
            "GRANT USAGE ON SCHEMA {tenant} TO \"{build}\", \"{server}\"; \
             GRANT SELECT ON {tenant}.workflow_packages TO \"{build}\", \"{server}\""
        ))
        .expect("the grants of 0.15");
    second
        .connect()
        .batch_execute(&format!("GRANT USAGE ON SCHEMA public TO \"{build}\""))
        .expect("a different database uses the build role");

    admin
        .migrate_tenant_schema(&tenant)
        .await
        .expect("a start of this release");
    let after_start = first.roles();
    let members = admin
        .list_old_role_members(std::slice::from_ref(&tenant))
        .await;
    let removed = admin.remove_tenant(&tenant, &tenant).await;
    let left = roles_with(&tenant);
    server_sql(&format!("DROP ROLE {member}"));

    for role in [&build, &server] {
        assert!(after_start.contains(role), "{role}: {after_start:?}");
    }
    assert_eq!(
        members.expect("the members"),
        [OldRoleMember {
            role: server,
            member
        }],
        "the user of the server is not in the list"
    );
    removed.expect("the delete does not fail on the role that stays");
    assert_eq!(left, [build], "the role that a different database uses");
}

/// A server of 0.15 deletes a tenant and leaves the new roles, with the
/// password of the build role. The next create clears that password.
#[tokio::test]
#[serial]
async fn a_create_clears_the_password_of_a_build_role_that_was_left() {
    let tenant = short_name("t1714_left");
    let database = OwnDatabase::named(&short_name("t1714_db"));
    let admin = database.admin();
    create(&admin, &tenant).await.expect("create");
    let login = admin
        .issue_build_password(&tenant)
        .await
        .expect("build password");
    let before = read_as(&database, &tenant, &login.role, &login.password);
    // The statements of the delete of 0.15.
    database
        .connect()
        .batch_execute(&format!(
            "DROP SCHEMA {tenant} CASCADE; DROP USER {tenant}; \
             DROP ROLE IF EXISTS \"{tenant}$build\"; DROP ROLE IF EXISTS \"{tenant}$server\""
        ))
        .expect("the delete of 0.15");
    let again = create(&admin, &tenant).await;
    let after = read_as(&database, &tenant, &login.role, &login.password);
    let cleaned = admin.remove_tenant(&tenant, &tenant).await;
    let left = roles_with(&tenant);

    before.expect("login").expect("the build login works");
    again.expect("the second create uses the roles that are there");
    assert_eq!(after, Err("no login".to_string()));
    cleaned.expect("clean up");
    assert_eq!(left, Vec::<String>::new());
}

/// A tenant name of 63 bytes, a database name of 63 bytes, and a database
/// name with upper case and a space: the pool opens, a second start changes
/// no role, and the delete leaves none. Two long tenant names have one start
/// of 40 characters, and an old role name of 0.15 is there: none of them is a
/// role of a different database.
#[tokio::test]
#[serial]
async fn long_and_unusual_names_work() {
    let id = uuid::Uuid::new_v4().simple().to_string();
    for database_name in [
        format!("t1714_{id}_{}", "d".repeat(63 - 7 - id.len())),
        format!("T1714 {id}"),
    ] {
        let database = OwnDatabase::named(&database_name);
        let admin = database.admin();
        let start = format!("t1714_{id}_{}", "a".repeat(62 - 7 - id.len()));
        let tenants = [format!("{start}a"), format!("{start}b")];
        for tenant in &tenants {
            assert_eq!(tenant.len(), 63);
            create(&admin, tenant).await.expect("create");
        }
        // The role that 0.15 makes for the first one.
        let old = {
            use sha2::Digest;
            let digest = hex::encode(&sha2::Sha256::digest(tenants[0].as_bytes())[..8]);
            format!("{}$build${digest}", &tenants[0][..40])
        };
        database
            .connect()
            .batch_execute(&format!(
                "CREATE ROLE \"{old}\" LOGIN NOINHERIT; \
                 GRANT USAGE ON SCHEMA {} TO \"{old}\"",
                tenants[0]
            ))
            .expect("the role of 0.15");
        let roles = database.roles();
        let mut outcomes = Vec::new();
        for tenant in &tenants {
            let started = admin.migrate_tenant_schema(tenant).await;
            let pool = open_tenant_database(&database.url(), tenant, 1)
                .await
                .expect("the pool");
            outcomes.push((
                started.map(|_| ()).map_err(|e| e.to_string()),
                pool.get_postgres_connection()
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
            ));
            pool.close();
        }
        let after = database.roles();
        for tenant in &tenants {
            admin.remove_tenant(tenant, tenant).await.expect("remove");
        }
        let left = roles_with(&id);

        for (started, opened) in outcomes {
            started.expect("a second start");
            opened.expect("the pool gives a connection");
        }
        // Two tenants, each with its user and its two roles, and the old one.
        assert_eq!(roles.len(), 7, "{roles:?}");
        assert_eq!(after, roles);
        assert_eq!(left, Vec::<String>::new());
    }
}

/// Two tenants with the package catalog (CLOACINA-T-1777). Neither sees a
/// package or a blob of the other one. The build role of a tenant stores a
/// build in its own catalog, and has only the rights that the design names.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_catalog_and_a_build_role_stay_in_their_tenant() {
    use cloacina::dal::unified::package_catalog::{PackageBlobStore, PackageIndex};
    use fidius_catalog::{BlobRef, BlobStore, Build, CatalogError, CatalogIndex, Entry, Name};

    let tenants = [short_name("t1777_a"), short_name("t1777_b")];
    let database = OwnDatabase::named(&short_name("t1777_db"));
    let admin = database.admin();
    for tenant in &tenants {
        create(&admin, tenant).await.expect("create");
    }
    let servers = [
        open_tenant_database(&database.url(), &tenants[0], 2)
            .await
            .expect("the pool of a"),
        open_tenant_database(&database.url(), &tenants[1], 2)
            .await
            .expect("the pool of b"),
    ];
    let login = admin
        .issue_build_password(&tenants[0])
        .await
        .expect("build password");
    let build_url = cloacina::database::connection::inject_credentials(
        &database.url(),
        &login.role,
        &login.password,
    )
    .expect("url");
    let builder = Database::new_with_schema(&build_url, "", 2, Some(&tenants[0]));

    // The server of tenant a publishes a package.
    let namespace = Name::new("tenant").unwrap();
    let archive = BlobRef::of(b"archive");
    let manifest = serde_json::from_value(serde_json::json!({
        "package": {
            "name": "tool", "version": "1.0.0", "interface": "test", "interface_version": 1,
        },
        "metadata": {},
    }))
    .unwrap();
    let entry = Entry::new(namespace.clone(), manifest, archive.digest, archive).unwrap();
    let [index_a, index_b] = servers.clone().map(PackageIndex::new);
    let [blobs_a, blobs_b] = servers.clone().map(PackageBlobStore::new);
    blobs_a
        .put(&archive.digest, b"archive".as_slice().into())
        .await
        .expect("put");
    index_a.publish(&entry).await.expect("publish");

    // Its build role reads the archive, stores a library two times, and adds
    // the build.
    let (build_index, build_blobs) = (
        PackageIndex::new(builder.clone()),
        PackageBlobStore::new(builder.clone()),
    );
    build_blobs.get(&archive.digest).await.expect("get");
    let library = BlobRef::of(b"library");
    for _ in 0..2 {
        build_blobs
            .put(&library.digest, b"library".as_slice().into())
            .await
            .expect("the build role stores a blob");
    }
    let build = Build {
        platform: "test".to_string(),
        abi_version: 700,
        library,
        statement: library,
        signature: None,
    };
    build_index
        .add_build(&entry.id, &build)
        .await
        .expect("the build role adds a build");
    let stored = index_a
        .resolve(&namespace, &entry.id.name, Some(&entry.id.version))
        .await
        .expect("resolve");
    assert_eq!(stored.builds, [build]);

    // Tenant b sees none of it.
    assert!(index_b.list(&namespace).await.expect("list").is_empty());
    let resolved = index_b
        .resolve(&namespace, &entry.id.name, Some(&entry.id.version))
        .await;
    assert!(
        matches!(resolved, Err(CatalogError::PackageNotFound { .. })),
        "{resolved:?}"
    );
    for blob in [archive, library] {
        assert!(!blobs_b.contains(&blob.digest).await.expect("contains"));
    }

    // The rights of the build role of tenant a, on the tables of the catalog.
    let rights = names(
        &mut database.connect(),
        &format!(
            "SELECT table_schema || '.' || table_name || ' ' || privilege_type AS name \
             FROM information_schema.role_table_grants \
             WHERE grantee = '{role}' \
               AND (table_name LIKE 'catalog_%' \
                    OR table_name IN ('workflow_registry', 'signing_keys')) \
             UNION ALL \
             SELECT table_schema || '.' || table_name || ' UPDATE ' || column_name \
             FROM information_schema.role_column_grants \
             WHERE grantee = '{role}' AND privilege_type = 'UPDATE' \
               AND table_name = 'workflow_registry' \
             ORDER BY 1",
            role = login.role
        ),
    );
    let expected = [
        "catalog_packages INSERT",
        "catalog_packages SELECT",
        "catalog_packages UPDATE",
        "catalog_versions INSERT",
        "catalog_versions SELECT",
        "catalog_versions UPDATE",
        "workflow_registry INSERT",
        "workflow_registry SELECT",
        "workflow_registry UPDATE stored_at",
    ]
    .map(|right| format!("{}.{right}", tenants[0]));
    assert_eq!(rights, expected);
    let mut conn = PgConnection::establish(&build_url).expect("the build role logs in");
    for table in ["workflow_registry", "catalog_packages", "catalog_versions"] {
        let refused = conn
            .batch_execute(&format!("SELECT count(*) FROM {}.{table}", tenants[1]))
            .expect_err("a build role reads a different tenant");
        assert!(
            refused.to_string().contains("permission denied"),
            "{refused}"
        );
    }

    drop(conn);
    builder.close();
    for server in servers {
        server.close();
    }
    for tenant in &tenants {
        admin.remove_tenant(tenant, tenant).await.expect("clean up");
    }
}

/// The builder keys on a server (CLOACINA-T-1779). They are in the global
/// table: a compiler that the server did not start writes its public key
/// there, and the build role of the tenant reads none of them. A copy of the
/// database, as a restore makes one, opens the keys with the same server key.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn the_builder_keys_are_global_and_a_copied_database_opens_them() {
    use cloacina::dal::DAL;
    use cloacina::database::GLOBAL_SCHEMA;
    use cloacina::security::{BuilderKey, BuilderKeyStore, key_database, tenant_org_id};

    let (tenant, kek) = (short_name("t1779"), [3; 32]);
    let org = tenant_org_id(&tenant);
    let database = OwnDatabase::named(&short_name("t1779_db"));
    let admin = database.admin();
    create(&admin, &tenant).await.expect("create");
    let own = Database::new_with_schema(&database.url(), "", 1, Some(&tenant));
    let program = async || {
        let keys = key_database(&database.url(), &own).await;
        BuilderKeyStore::new(DAL::new(keys.expect("the key database of a program")))
    };

    // No server: the key goes to the schema of the program.
    let held = BuilderKey::generate();
    program()
        .await
        .register_compiler_key(org, &held)
        .await
        .expect("register with no server");
    let in_own = BuilderKeyStore::new(DAL::new(own.clone()));
    assert_eq!(in_own.trusted(org).await.unwrap(), [held.public_key()]);

    Database::new(&database.url(), "cloacina", 1)
        .run_migrations()
        .await
        .expect("the migrations of public");
    admin
        .split_global_schema()
        .await
        .expect("the global schema");
    let server = |url: &str| {
        let pool = Database::new(url, "cloacina", 1)
            .with_search_path_head(GLOBAL_SCHEMA)
            .expect("the pool of the server");
        (BuilderKeyStore::new(DAL::new(pool.clone())), pool)
    };
    let (keys, pool) = server(&database.url());
    let made = keys.ensure(org, &kek).await.expect("the server key");
    program()
        .await
        .register_compiler_key(org, &held)
        .await
        .expect("register next to a server");
    assert_eq!(
        keys.trusted(org).await.unwrap(),
        [made.public_key(), held.public_key()]
    );

    let login = admin.issue_build_password(&tenant).await.expect("password");
    let build_url = cloacina::database::connection::inject_credentials(
        &database.url(),
        &login.role,
        &login.password,
    )
    .expect("url");
    for schema in [GLOBAL_SCHEMA, tenant.as_str()] {
        let refused = PgConnection::establish(&build_url)
            .expect("the build role logs in")
            .batch_execute(&format!("SELECT * FROM {schema}.signing_keys"))
            .expect_err("a build role reads the builder keys");
        assert!(
            refused.to_string().contains("permission denied"),
            "{refused}"
        );
    }

    pool.close();
    own.close();
    server_sql(&format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}'",
        database.name
    ));
    let copy_name = short_name("t1779_copy");
    server_sql(&format!(
        "CREATE DATABASE {copy_name} TEMPLATE {}",
        database.name
    ));
    let copy = OwnDatabase { name: copy_name };
    let (restored, pool) = server(&copy.url());
    let opened = restored.ensure(org, &kek).await.expect("the same key");
    assert_eq!(opened.public_key(), made.public_key());
    assert_eq!(restored.trusted(org).await.unwrap().len(), 2);
    pool.close();
}
