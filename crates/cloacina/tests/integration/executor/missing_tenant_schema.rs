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

//! A pool or a runner of a tenant schema that does not exist works in no
//! other schema (CLOACINA-T-1686). PostgreSQL takes a `search_path` whose
//! first schema is missing, or cannot be used by the role, and finds each
//! table in `public`. Each test here runs with the flags of a new process:
//! it turns no check on.

#![cfg(feature = "postgres")]

use std::sync::Arc;

use cloacina::context::Context;
use cloacina::database::{Database, DatabaseAdmin, TenantConfig};
use cloacina::executor::WorkflowExecutor;
use cloacina::runner::DefaultRunner;
use cloacina::*;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use serde_json::Value;
use serial_test::serial;

use crate::fixtures::postgres_test_url;

#[derive(QueryableByName)]
struct CountRow {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

fn new_name(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn admin_sql(sql: &str) {
    let mut conn = PgConnection::establish(&postgres_test_url()).expect("connect");
    conn.batch_execute(sql).expect("admin sql");
}

/// The rows of `public.workflow_executions` with this workflow name.
fn public_executions(workflow_name: &str) -> i64 {
    let mut conn = PgConnection::establish(&postgres_test_url()).expect("connect");
    diesel::sql_query(
        "SELECT count(*) AS n FROM public.workflow_executions WHERE workflow_name = $1",
    )
    .bind::<diesel::sql_types::Text, _>(workflow_name)
    .get_result::<CountRow>(&mut conn)
    .expect("count")
    .n
}

/// The tables of Cloacina in `public`, as a deployment with one runner on the
/// default schema has them.
async fn migrate_public() {
    let public = Database::new(&postgres_test_url(), "cloacina", 1);
    public.run_migrations().await.expect("migrate public");
    public.close();
}

#[task(id = "t1686_marker_task", dependencies = [])]
async fn t1686_marker_task(context: &mut Context<Value>) -> Result<(), TaskError> {
    context.insert("executed", Value::Bool(true))?;
    Ok(())
}

/// A workflow of one task for the tenant `schema`, registered on `runtime`.
fn tenant_workflow(schema: &str, runtime: &cloacina::Runtime) -> Workflow {
    let workflow = Workflow::builder(&format!("t1686_{schema}"))
        .tenant(schema)
        .description("A workflow of a tenant whose schema is removed")
        .add_task(Arc::new(t1686_marker_task_task()))
        .unwrap()
        .build()
        .unwrap();
    let namespace = TaskNamespace::new(
        workflow.tenant(),
        workflow.package(),
        workflow.name(),
        "t1686_marker_task",
    );
    let task = Arc::new(t1686_marker_task_task());
    runtime.register_task(namespace, move || task.clone());
    runtime.register_workflow(workflow.name().to_string(), {
        let workflow = workflow.clone();
        move || workflow.clone()
    });
    workflow
}

/// Start a runner for `schema` on `url`, remove the schema, and ask the
/// runner for an execution. Gives the error text of that call.
async fn execute_after_the_schema_is_dropped(url: &str, schema: &str) -> String {
    let runtime = cloacina::Runtime::new();
    let workflow = tenant_workflow(schema, &runtime);
    let runner = DefaultRunner::builder()
        .database_url(url)
        .schema(schema)
        .runtime(runtime)
        .build()
        .await
        .expect("the runner starts: its schema exists");

    admin_sql(&format!("DROP SCHEMA {schema} CASCADE"));

    let outcome = runner.execute_async(workflow.name(), Context::new()).await;
    let _ = runner.shutdown().await;
    let rows = public_executions(workflow.name());
    assert_eq!(
        rows, 0,
        "the runner of '{schema}' wrote an execution to public"
    );
    match outcome {
        Ok(_) => panic!("the runner of '{schema}' took an execution with no schema"),
        Err(e) => e.to_string(),
    }
}

/// A runner on a role that may reach `public`: its schema is removed while it
/// runs. An execution is refused with the schema name, and `public` gets no
/// row.
#[tokio::test]
#[serial]
async fn a_runner_whose_schema_is_removed_does_not_work_in_public() {
    migrate_public().await;
    let schema = new_name("t1686_gone");

    let error = execute_after_the_schema_is_dropped(&postgres_test_url(), &schema).await;

    assert!(
        error.contains(&format!("search_path mismatch: expected '{schema}'")),
        "{error}"
    );
}

/// The same with the database user of the tenant, which may reach only its
/// own schema: the error names the schema, not a table of `public`.
#[tokio::test]
#[serial]
async fn a_runner_of_a_tenant_user_whose_schema_is_removed_names_the_schema() {
    migrate_public().await;
    let schema = new_name("t1686_own");
    let username = new_name("t1686_user");
    let admin = DatabaseAdmin::new(Database::new(&postgres_test_url(), "cloacina", 2));
    let creds = admin
        .create_tenant(TenantConfig {
            schema_name: schema.clone(),
            username: username.clone(),
            password: String::new(),
        })
        .await
        .expect("create the tenant");
    let error = execute_after_the_schema_is_dropped(&creds.connection_string, &schema).await;
    admin
        .remove_tenant(&schema, &username)
        .await
        .expect("remove the roles of the tenant");

    assert!(
        error.contains(&format!("search_path mismatch: expected '{schema}'")),
        "{error}"
    );
}

/// The steps of the how-to "Configure PostgreSQL Schema-Based Multi-Tenancy":
/// a runner starts with the database user that `create_tenant` made. That
/// user has no `CREATE` right on the database, and needs none: its schema
/// exists (CLOACINA-T-1702).
#[tokio::test]
#[serial]
async fn a_runner_starts_with_the_user_of_its_tenant() {
    let schema = new_name("t1702_secure");
    let username = new_name("t1702_user");
    let admin = DatabaseAdmin::new(Database::new(&postgres_test_url(), "cloacina", 2));
    let creds = admin
        .create_tenant(TenantConfig {
            schema_name: schema.clone(),
            username: username.clone(),
            password: String::new(),
        })
        .await
        .expect("create the tenant");

    let runner = DefaultRunner::with_schema(&creds.connection_string, &creds.schema_name).await;
    let started = match runner {
        Ok(runner) => {
            let checkout = runner
                .database()
                .get_connection_with_schema()
                .await
                .map(|_| ());
            let _ = runner.shutdown().await;
            checkout.map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    };
    let removed = admin.remove_tenant(&schema, &username).await;

    started.expect("the runner starts and its pool gives a connection");
    removed.expect("remove the tenant");
}

/// The pool of a tenant as the server and `cloacinactl admin cleanup-events
/// --tenant` open it. The schema is gone and its server role stays
/// (CLOACINA-T-1663): the pool gives no connection.
#[tokio::test]
#[serial]
async fn the_pool_of_a_removed_tenant_whose_server_role_stays_gives_no_connection() {
    let schema = new_name("t1686_role");
    let database = Database::new(&postgres_test_url(), "cloacina", 1)
        .database_name()
        .await
        .expect("the name of the database");
    let role = cloacina::database::server_role_name(&schema, &database);
    admin_sql(&format!(
        "CREATE ROLE \"{role}\" NOLOGIN; GRANT \"{role}\" TO CURRENT_USER;"
    ));
    let db = cloacina::database::open_tenant_database(&postgres_test_url(), &schema, 2)
        .await
        .expect("open the pool");

    let checkout = db.get_connection_with_schema().await.map(|_| ());
    db.close();
    admin_sql(&format!("DROP ROLE \"{role}\""));

    let error = match checkout {
        Ok(()) => panic!("the pool gave a connection that reads public"),
        Err(e) => e.to_string(),
    };
    assert!(
        error.contains(&format!(
            "search_path mismatch: expected '{schema}', got Some(\"public\")"
        )),
        "{error}"
    );
}

/// PostgreSQL folds a schema name with capital letters to lower case. The
/// check of the pool compares the folded name, so such a runner starts and
/// its pool gives connections.
#[tokio::test]
#[serial]
async fn a_schema_name_with_capital_letters_passes_the_check() {
    let schema = new_name("T1686_Mixed");
    let runner = DefaultRunner::with_schema(&postgres_test_url(), &schema)
        .await
        .expect("the runner starts");

    let checkout = runner
        .database()
        .get_connection_with_schema()
        .await
        .map(|_| ());
    let exists = runner.database().tenant_schema_exists().await;
    let _ = runner.shutdown().await;
    admin_sql(&format!("DROP SCHEMA {schema} CASCADE"));

    checkout.expect("the checkout succeeds");
    assert_eq!(exists, Ok(Some(true)));
}

/// `setup_schema` as a role that may make schemas and may not use this one:
/// the migrations must not run in `public`.
#[tokio::test]
#[serial]
async fn the_setup_of_a_schema_that_the_role_cannot_use_is_an_error() {
    let schema = new_name("t1686_closed");
    let role = new_name("t1686_maker");
    let url = postgres_test_url();
    let database_name = url.rsplit('/').next().expect("a database name");
    admin_sql(&format!(
        "CREATE SCHEMA {schema}; CREATE ROLE {role} LOGIN PASSWORD 'robin'; \
         GRANT CREATE ON DATABASE \"{database_name}\" TO {role};"
    ));
    let mut role_url = url::Url::parse(&url).expect("the test URL parses");
    role_url.set_username(&role).expect("username");
    role_url.set_password(Some("robin")).expect("password");
    let db = Database::new_with_schema(role_url.as_str(), "cloacina", 1, Some(&schema));

    let setup = db.setup_schema(&schema).await;
    db.close();
    admin_sql(&format!(
        "DROP SCHEMA {schema} CASCADE; \
         REVOKE CREATE ON DATABASE \"{database_name}\" FROM {role}; DROP ROLE {role};"
    ));

    let error = setup.expect_err("the setup must fail");
    assert!(error.contains(&format!("the schema '{schema}'")), "{error}");
}
