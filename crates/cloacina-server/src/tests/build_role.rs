/*
 *  Copyright 2026 Colliery Software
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

//! The build role of a tenant (CLOACINA-T-1063), on Postgres. Each test
//! connects as the build role, with the password that the server issues. It
//! shows what the role reaches:
//!
//! - each query of a compiler build, of Python vendoring and of the
//!   per-target fill succeeds;
//! - Postgres refuses the schema of another tenant and each table of
//!   `public`;
//! - Postgres refuses a table that the tenant schema does not have, and does
//!   not read it from `public`;
//! - with the keys that the server gives, a build of the role checks the
//!   author, and stores a signed build in the catalog;
//! - the role reaches a table that a later migration makes;
//! - tenant delete drops the role.
//!
//! All tests share the database. Each test makes tenants with names of its
//! own, and drops their schemas and roles at the end. No test prints a
//! password.

use super::support::{admin_database, all_migrations, make_tenant};
use super::*;

use cloacina::dal::PackageBlobStore;
use cloacina::database::DatabaseAdmin;
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use diesel::connection::SimpleConnection;
use diesel::migration::Migration;
use diesel::pg::PgConnection;
use diesel::prelude::*;
use diesel_migrations::MigrationHarness;

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

fn admin_connection() -> PgConnection {
    PgConnection::establish(TEST_DB_URL).expect("connect")
}

fn unique(label: &str) -> String {
    format!(
        "t1063_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

/// The URL of the build role of a tenant, with a password that the server just
/// set.
async fn build_url(admin: &DatabaseAdmin, schema: &str) -> String {
    let credential = admin
        .issue_build_password(schema)
        .await
        .expect("issue build password");
    cloacina::database::connection::inject_credentials(
        TEST_DB_URL,
        &credential.role,
        &credential.password,
    )
    .expect("build role url")
}

/// A connection of the build role, with the `search_path` of a tenant
/// compiler (`<tenant>, public`).
fn build_connection(url: &str, schema: &str) -> PgConnection {
    let mut conn = PgConnection::establish(url)
        .unwrap_or_else(|_| panic!("the build role of {schema} logs in"));
    conn.batch_execute(&format!("SET search_path TO {schema}, public"))
        .expect("search path");
    conn
}

/// `Ok` when Postgres runs `sql`, else the error text (with no password).
fn try_sql(conn: &mut PgConnection, sql: &str) -> Result<(), String> {
    conn.batch_execute(sql).map_err(|e| e.to_string())
}

fn refused(conn: &mut PgConnection, sql: &str) {
    let err = try_sql(conn, sql).expect_err(sql);
    assert!(
        err.contains("permission denied"),
        "{sql}: refused for another reason: {err}"
    );
}

fn role_count(role: &str) -> i64 {
    diesel::sql_query("SELECT COUNT(*) AS n FROM pg_roles WHERE rolname = $1")
        .bind::<diesel::sql_types::Text, _>(role)
        .get_result::<Count>(&mut admin_connection())
        .expect("count")
        .n
}

async fn drop_tenants(admin: &DatabaseAdmin, tenants: &[&str]) {
    for tenant in tenants {
        let _ = admin.remove_tenant(tenant, tenant).await;
        // A schema made by hand has no tenant role; drop what is left.
        let _ = admin_connection().batch_execute(&format!(
            "DROP SCHEMA IF EXISTS {tenant} CASCADE; DROP ROLE IF EXISTS \"{}\";",
            build_role(tenant)
        ));
    }
}

/// Each call that a tenant compiler makes to the database, as the build role.
/// The calls are: claim, read the source, heartbeat, and store providers
/// (primary and per target). Then: store and clear vendored Python sets,
/// success, failure, the sweeper, the queue count, and the per-target scan and
/// fill.
#[tokio::test]
#[serial]
async fn the_build_role_runs_every_query_of_a_compiler() {
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = make_tenant(&cleanup, &admin, &unique("build")).await;

    // The upload, as the server does it (admin role, tenant schema).
    let package = std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture");
    let tenant_admin_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(&tenant))
            .expect("tenant database");
    let mut uploader = WorkflowRegistryImpl::new(
        PackageBlobStore::new(tenant_admin_db.clone()),
        tenant_admin_db.clone(),
    )
    .expect("registry");
    let package_id = uploader
        .register_workflow_package(package)
        .await
        .expect("upload");

    // The compiler, as the build role.
    let url = build_url(&admin, &tenant).await;
    let build_db = cloacina::Database::try_new_with_schema(&url, "cloacina", 2, Some(&tenant))
        .expect("build database");
    let registry =
        WorkflowRegistryImpl::new(PackageBlobStore::new(build_db.clone()), build_db.clone())
            .expect("registry");
    let dal = cloacina::dal::DAL::new(build_db.clone());

    let outcome = async {
        let stats = registry
            .build_queue_stats()
            .await
            .map_err(|e| format!("queue stats: {e}"))?;
        if stats.pending != 1 {
            return Err(format!("queue: {} pending", stats.pending));
        }
        let claim = registry
            .claim_next_build()
            .await
            .map_err(|e| format!("claim: {e}"))?
            .ok_or("nothing claimed")?;
        let (meta, _source) = registry
            .get_package_archive(claim.id)
            .await
            .map_err(|e| format!("source: {e}"))?
            .ok_or("no source")?;
        registry
            .heartbeat_build(claim.id)
            .await
            .map_err(|e| format!("heartbeat: {e}"))?;
        let provider = || {
            vec![(
                "probe".to_string(),
                "0.1.0".to_string(),
                "wasm".to_string(),
                b"provider".to_vec(),
            )]
        };
        registry
            .store_package_providers(&meta.package_name, &meta.version, None, provider())
            .await
            .map_err(|e| format!("providers: {e}"))?;
        registry
            .store_package_providers(
                &meta.package_name,
                &meta.version,
                Some("x86_64-unknown-linux-gnu"),
                provider(),
            )
            .await
            .map_err(|e| format!("providers per target: {e}"))?;
        registry
            .store_python_vendor(
                claim.id,
                &meta.package_name,
                &meta.version,
                vec![("x86_64-linux".to_string(), b"vendored".to_vec())],
                Some(vec!["x86_64-linux".to_string()]),
            )
            .await
            .map_err(|e| format!("store vendored set: {e}"))?;
        registry
            .clear_python_vendor(&meta.package_name, &meta.version)
            .await
            .map_err(|e| format!("clear vendored sets: {e}"))?;
        registry
            .mark_build_success_with_docs(
                claim.id,
                Vec::new(),
                std::collections::HashMap::new(),
                Vec::new(),
                Vec::new(),
            )
            .await
            .map_err(|e| format!("success: {e}"))?;
        // CLOACINA-T-1499: the maintenance build counts a failed fetch and
        // puts off a check.
        registry
            .list_packages_to_check_interface(10)
            .await
            .map_err(|e| format!("packages to check: {e}"))?;
        registry
            .record_fetch_failure(claim.id, 1, std::time::Duration::from_secs(300))
            .await
            .map_err(|e| format!("failed fetch: {e}"))?;
        registry
            .defer_interface_check(claim.id, std::time::Duration::ZERO)
            .await
            .map_err(|e| format!("put off a check: {e}"))?;
        registry
            .sweep_stale_builds(std::time::Duration::from_secs(600))
            .await
            .map_err(|e| format!("sweep: {e}"))?;
        // The per-target compiler.
        let target = "aarch64-unknown-linux-gnu";
        dal.workflow_packages()
            .find_packages_missing_target_artifact(target, None, None)
            .await
            .map_err(|e| format!("missing artifacts: {e}"))?;
        dal.workflow_packages()
            .find_packages_missing_target_provider(target, None, None)
            .await
            .map_err(|e| format!("missing providers: {e}"))?;
        registry
            .store_target_build(claim.id, target, b"library for the target".to_vec())
            .await
            .map_err(|e| format!("store artifact: {e}"))?;
        // A failed build: the server puts the row back in the queue (as a
        // rebuild request does), the compiler claims and fails it.
        uploader
            .request_recompile(claim.id)
            .await
            .map_err(|e| format!("recompile (admin): {e}"))?;
        let again = registry
            .claim_next_build()
            .await
            .map_err(|e| format!("second claim: {e}"))?
            .ok_or("nothing claimed the second time")?;
        registry
            .mark_build_failed(again.id, "probe failure")
            .await
            .map_err(|e| format!("failure: {e}"))?;
        Ok::<_, String>(())
    }
    .await;

    build_db.close();
    tenant_admin_db.close();
    let _ = package_id;
    drop_tenants(&admin, &[&tenant]).await;
    admin_db.close();

    outcome.expect("every compiler query succeeds as the build role");
}

/// A Rust package with the signature of `author`.
fn signed_rust_package(name: &str, author: &cloacina::crypto::GeneratedKeypair) -> Vec<u8> {
    let plain = std::fs::read(fixture_path("python-workflow.cloacina")).expect("fixture");
    let rust = package_signing::repack(&plain, |source| {
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n\
             interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
             extension = \"cloacina\"\n\n[metadata]\nlanguage = \"rust\"\n\
             workflow_name = \"{name}\"\n"
        );
        std::fs::write(source.join("package.toml"), manifest).expect("package.toml");
        std::fs::create_dir_all(source.join("src")).expect("src");
        std::fs::write(source.join("src/lib.rs"), "").expect("lib.rs");
    });
    package_signing::sign(&rust, author)
}

/// CLOACINA-T-1781: a build of the server has the build role and the keys that
/// the server gives it. It checks the author before it gets the source. Of two
/// compilers that end one build at the same time, one stores it: signed, in
/// the catalog and in service. After a revoke, the keys of the next build
/// refuse the author.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_build_of_the_server_checks_the_author_and_stores_a_signed_build() {
    use crate::actuator::compiler::{AdminBuildCredentials, BuildCredentials, BuildKeys};
    use cloacina::registry::RegistryError;
    use cloacina::security::{AuthorTrust, DbKeyManager, KeyManager, tenant_org_id};

    let state = test_state().await;
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = make_tenant(&cleanup, &admin, &unique("signed")).await;
    let org = tenant_org_id(&tenant);
    let author = cloacina::crypto::generate_signing_keypair();
    let trusted = DbKeyManager::new(cloacina::dal::DAL::new(state.database.clone()));
    let key = trusted
        .trust_public_key(org, &author.public_key, Some("robin"))
        .await
        .expect("trust");
    let credentials =
        AdminBuildCredentials::new(state.database.clone(), SecurityConfig::require_signatures());
    let keys = async || BuildKeys {
        builder: Some(
            crate::builder_keys::store(&state.database)
                .ensure(org, &[81; 32])
                .await
                .expect("builder key"),
        ),
        ..credentials.keys(&tenant).await.expect("keys")
    };

    let tenant_db =
        cloacina::Database::try_new_with_schema(TEST_DB_URL, "cloacina", 2, Some(&tenant))
            .expect("tenant database");
    let mut server =
        WorkflowRegistryImpl::new(PackageBlobStore::new(tenant_db.clone()), tenant_db.clone())
            .expect("registry")
            .author_trust(AuthorTrust::of_tenant(
                &tenant,
                state.database.clone(),
                &SecurityConfig::require_signatures(),
            ));
    let package = signed_rust_package("t1781-jobs", &author);
    let id = server.register_workflow_package(package).await;
    let id = id.expect("upload");

    let url = build_url(&admin, &tenant).await;
    let compiler = |keys: &BuildKeys| {
        let db = cloacina::Database::try_new_with_schema(&url, "cloacina", 2, Some(&tenant))
            .expect("build database");
        WorkflowRegistryImpl::new(PackageBlobStore::new(db.clone()), db)
            .expect("registry")
            .author_trust(AuthorTrust::from_text(&keys.authors).expect("author keys"))
            .builder_key(keys.builder.clone())
    };
    let given = keys().await;
    let compilers = [compiler(&given), compiler(&given)];
    let claim = compilers[0].claim_next_build().await.expect("claim");
    assert_eq!(claim.expect("a build").id, id);
    let folder = tempfile::tempdir().unwrap();
    for (n, compiler) in compilers.iter().enumerate() {
        let source = compiler
            .fetch_source(id, &folder.path().join(n.to_string()))
            .await
            .expect("source");
        assert!(source.dir.join("src/lib.rs").is_file());
    }

    let (one, two) = tokio::join!(
        compilers[0].mark_build_success(id, b"library".to_vec()),
        compilers[1].mark_build_success(id, b"library".to_vec()),
    );
    assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
    let lost = one.and(two).unwrap_err().to_string();
    assert!(lost.contains("stale build claim"), "{lost}");
    // The SHA-256 of the library is in the entry.
    let rows = diesel::sql_query(format!(
        "SELECT COUNT(*) AS n FROM {tenant}.catalog_versions \
         WHERE active AND jsonb_array_length(entry::jsonb -> 'builds') = 1 \
         AND entry::text LIKE '%{}%'",
        "b718f1354f7247312eca086d9a024afe5fa717ddea5adeddd6f12bcf945b2e8c"
    ))
    .get_result::<Count>(&mut admin_connection())
    .expect("catalog");
    assert_eq!(rows.n, 1, "one signed build in service");

    trusted
        .revoke_trusted_key(org, key.id)
        .await
        .expect("revoke");
    let refused = compiler(&keys().await)
        .fetch_source(id, &folder.path().join("late"))
        .await;
    assert!(
        matches!(&refused, Err(RegistryError::AuthorRefused { code, .. }) if *code == "signer_revoked"),
        "{refused:?}"
    );
    assert!(!folder.path().join("late").exists());

    tenant_db.close();
    drop_tenants(&admin, &[&tenant]).await;
    admin_db.close();
}

/// CLOACINA-T-1087: the schema check of the compiler at start, as the build
/// role. It reads the applied migrations and the release row of its schema.
/// It finds nothing pending on a tenant that the server made.
#[tokio::test]
#[serial]
async fn the_build_role_reads_the_schema_check_of_a_compiler() {
    use cloacina::database::schema_release::{RELEASE, schema_status};
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    admin_db.run_migrations().await.expect("public migrations");
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = make_tenant(&cleanup, &admin, &unique("status")).await;
    let url = build_url(&admin, &tenant).await;

    let compiler_db = cloacina::Database::try_new_with_schema(&url, "", 1, Some(&tenant))
        .expect("build role database");
    let status = schema_status(&compiler_db).await;
    compiler_db.close();
    drop_tenants(&admin, &[&tenant]).await;
    admin_db.close();

    let status = status.expect("the build role reads its schema");
    assert_eq!(status.pending, 0);
    assert_eq!(status.written_by.as_deref(), Some(RELEASE));
}

/// The build role of one tenant reaches no schema of another tenant and no
/// table of `public`. It reaches no table of its own schema outside the build
/// tables, and it can make nothing. Postgres refuses a table that its schema
/// does not have, and does not read it from `public`.
#[tokio::test]
#[serial]
async fn the_build_role_reaches_only_its_own_build_tables() {
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    admin_db.run_migrations().await.expect("public migrations");
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = make_tenant(&cleanup, &admin, &unique("mine")).await;
    let other = make_tenant(&cleanup, &admin, &unique("other")).await;

    let url = build_url(&admin, &tenant).await;
    let mut conn = build_connection(&url, &tenant);

    // Its own build tables.
    for table in [
        "workflow_packages",
        "workflow_registry",
        "catalog_packages",
        "catalog_versions",
        "package_providers",
        "package_artifacts",
    ] {
        try_sql(&mut conn, &format!("SELECT COUNT(*) FROM {table}"))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
    }
    // No more than its verbs.
    refused(&mut conn, "DELETE FROM workflow_packages");
    refused(&mut conn, "DELETE FROM workflow_registry");
    // Not the other tables of its own schema.
    refused(
        &mut conn,
        &format!("SELECT COUNT(*) FROM {tenant}.api_keys"),
    );
    refused(&mut conn, &format!("SELECT COUNT(*) FROM {tenant}.secrets"));
    // Another tenant's schema.
    refused(
        &mut conn,
        &format!("SELECT COUNT(*) FROM {other}.workflow_packages"),
    );
    refused(&mut conn, &format!("DELETE FROM {other}.workflow_packages"));
    // `public`'s tables, the build tables too.
    refused(&mut conn, "SELECT COUNT(*) FROM public.api_keys");
    refused(&mut conn, "SELECT COUNT(*) FROM public.local_accounts");
    refused(&mut conn, "SELECT COUNT(*) FROM public.workflow_packages");
    // It makes nothing, in its schema or in `public`.
    refused(&mut conn, "CREATE TABLE probe_t1063 (x INT)");
    refused(&mut conn, "CREATE TABLE public.probe_t1063 (x INT)");

    // A table the schema lacks: the name is found in `public`, and Postgres
    // refuses it; nothing of `public` is read.
    admin_connection()
        .batch_execute(&format!("DROP TABLE {tenant}.audit_events"))
        .expect("drop a table of the tenant");
    refused(&mut conn, "SELECT COUNT(*) FROM audit_events");

    drop(conn);
    drop_tenants(&admin, &[&tenant, &other]).await;
    admin_db.close();
}

/// `public` is a tenant like the others: the start makes its build role. The
/// role reaches the build tables of `public` and nothing else there. It
/// reaches no schema of a named tenant.
#[tokio::test]
#[serial]
async fn the_start_makes_the_build_role_of_public() {
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = make_tenant(&cleanup, &admin, &unique("named")).await;

    crate::startup_migrations::migrate_at_start(
        &admin_db,
        crate::startup_migrations::TenantSchemas::Named(&[]),
    )
    .await
    .expect("start migrations");
    assert_eq!(
        role_count(&build_role("public")),
        1,
        "the start makes the build role of public"
    );

    let url = build_url(&admin, "public").await;
    let mut conn = PgConnection::establish(&url).expect("the build role of public logs in");
    let outcome = (|| {
        for table in [
            "workflow_packages",
            "workflow_registry",
            "package_providers",
            "package_artifacts",
        ] {
            try_sql(&mut conn, &format!("SELECT COUNT(*) FROM public.{table}"))
                .map_err(|e| format!("{table}: {e}"))?;
        }
        for sql in [
            "SELECT COUNT(*) FROM public.api_keys".to_string(),
            "SELECT COUNT(*) FROM public.secrets".to_string(),
            "SELECT COUNT(*) FROM public.audit_events".to_string(),
            format!("SELECT COUNT(*) FROM {tenant}.workflow_packages"),
        ] {
            match try_sql(&mut conn, &sql) {
                Err(e) if e.contains("permission denied") => {}
                other => return Err(format!("{sql}: not refused: {other:?}")),
            }
        }
        Ok::<_, String>(())
    })();
    drop(conn);
    // The password goes: the next start of public's compiler sets a new one.
    admin_connection()
        .batch_execute(&format!(
            "ALTER ROLE \"{}\" WITH PASSWORD NULL",
            build_role("public")
        ))
        .expect("clear the password");
    drop_tenants(&admin, &[&tenant]).await;
    admin_db.close();
    outcome.expect("the build role of public");
}

/// A tenant that a version before `package_providers` (migration 039) made
/// gets its build role at the next start. The role reaches the table that the
/// migration makes at that start.
#[tokio::test]
#[serial]
async fn a_table_made_by_a_later_migration_reaches_the_build_role() {
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    admin_db.run_migrations().await.expect("public migrations");
    let admin = DatabaseAdmin::new(admin_db.clone());

    // A tenant schema at the level before 039, made by hand, with no build
    // role: an older server made it.
    let tenant = cleanup.tenant(&unique("old"));
    {
        let mut conn = admin_connection();
        conn.batch_execute(&format!(
            "CREATE SCHEMA {tenant}; SET search_path TO {tenant}, public;"
        ))
        .expect("schema");
        conn.applied_migrations().expect("migrations table");
        for migration in all_migrations()
            .iter()
            .take_while(|m| m.name().to_string() != "039_create_package_providers")
        {
            conn.run_migration(migration.as_ref())
                .expect("older migration");
        }
    }
    assert_eq!(role_count(&build_role(&tenant)), 0);

    // Before the migration: the role, made with the grants on the tables
    // that exist, has no `package_providers` to reach.
    admin.ensure_build_role(&tenant).await.expect("build role");
    let url = build_url(&admin, &tenant).await;
    let before = try_sql(
        &mut build_connection(&url, &tenant),
        &format!("SELECT COUNT(*) FROM {tenant}.package_providers"),
    );

    // The start migrates the tenant schema, then grants again.
    let migrated = admin.migrate_tenant_schema(&tenant).await;
    let after = try_sql(
        &mut build_connection(&url, &tenant),
        &format!("SELECT COUNT(*) FROM {tenant}.package_providers"),
    );

    drop_tenants(&admin, &[&tenant]).await;
    admin_db.close();

    assert!(
        before.as_ref().is_err_and(|e| e.contains("does not exist")),
        "before the migration the table is not there: {before:?}"
    );
    assert!(
        migrated.expect("migrate") > 0,
        "the tenant had migrations to run"
    );
    after.expect("the table made by the later migration reaches the build role");
}

/// The build role has no password until the server sets one. Tenant delete
/// drops the role. A second delete finds nothing to do.
#[tokio::test]
#[serial]
async fn tenant_create_makes_the_build_role_and_tenant_delete_drops_it() {
    let cleanup = Cleanup::new();
    let admin_db = admin_database();
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = make_tenant(&cleanup, &admin, &unique("gone")).await;
    let role = build_role(&tenant);
    let made = role_count(&role);

    // No password yet: no login (read as the superuser of the dev database).
    let no_password = diesel::sql_query(
        "SELECT COUNT(*) AS n FROM pg_authid WHERE rolname = $1 AND rolpassword IS NULL",
    )
    .bind::<diesel::sql_types::Text, _>(&role)
    .get_result::<Count>(&mut admin_connection())
    .expect("pg_authid")
    .n;
    let login_before_issue = no_password == 0;

    let first = admin.remove_tenant(&tenant, &tenant).await;
    let after = role_count(&role);
    let second = admin.remove_tenant(&tenant, &tenant).await;
    drop_tenants(&admin, &[&tenant]).await;
    admin_db.close();

    assert_eq!(made, 1, "tenant create makes the build role");
    assert!(
        !login_before_issue,
        "no login before the server sets a password"
    );
    first.expect("delete");
    assert_eq!(after, 0, "tenant delete drops the build role");
    second.expect("a second delete");
}
