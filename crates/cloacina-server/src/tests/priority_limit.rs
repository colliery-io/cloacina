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

//! The priority limit of a tenant (CLOACINA-T-1813). The tests cover who sets
//! and reads it, the runs that it holds, and migration 121. They need
//! Postgres, like the other router tests of this crate.

use super::priority_routes::Noop;
use super::support::{all_migrations, dal, make_state_tenant, send};
use super::*;

use crate::priority_authority::{PrincipalLookup, PublisherLimit};
use cloacina::dal::unified::priority_grants::{KIND_PACKAGE, PrioritySetter};
use cloacina_service_dal::ServiceDal;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel_migrations::MigrationHarness;
use serde_json::json;

fn limit_path(tenant: &str) -> String {
    format!("/v1/tenants/{tenant}/limits/priority")
}

/// The items of the audit record of `tenant` with `action`.
async fn audit_rows(
    state: &AppState,
    platform: &str,
    tenant: &str,
    action: &str,
) -> Vec<serde_json::Value> {
    let (status, body) = send(
        state,
        platform,
        "GET",
        &format!("/v1/tenants/{tenant}/audit?action={action}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"].as_array().expect("items").clone()
}

/// The count of held runs of `tenant` in `/metrics`.
fn held_runs(tenant: &str) -> u64 {
    let series = format!("cloacina_priority_held_total{{tenant=\"{tenant}\"}} ");
    shared_test_metrics_handle()
        .render()
        .lines()
        .find_map(|line| line.strip_prefix(&series)?.parse().ok())
        .unwrap_or(0)
}

/// A platform admin sets, changes and clears the limit. Each role of the
/// tenant that reads can read it. A tenant admin cannot change it, and a
/// different tenant cannot read it. A tenant with no setting has 0.
#[tokio::test]
#[serial]
async fn a_platform_admin_sets_the_limit_and_each_member_reads_it() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let a = make_state_tenant(&cleanup, &state, "t1813", "a").await;
    let b = make_state_tenant(&cleanup, &state, "t1813", "b").await;
    let platform = create_test_api_key(&state).await;
    let admin = create_tenant_api_key(&state, &a, "admin").await;
    let uri = limit_path(&a);

    let (status, body) = send(&state, &admin, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "tenant_id": a, "max_priority": 0 }));

    let (status, body) = send(
        &state,
        &platform,
        "PUT",
        &uri,
        Some(json!({ "max_priority": 4 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "tenant_id": a, "max_priority": 4 }));

    for role in ["read", "write", "admin"] {
        let key = create_tenant_api_key(&state, &a, role).await;
        let (status, body) = send(&state, &key, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{role}: {body}");
        assert_eq!(body["max_priority"], 4, "{role}: {body}");
        for (method, request) in [
            ("PUT", Some(json!({ "max_priority": 0 }))),
            ("DELETE", None),
        ] {
            let (status, body) = send(&state, &key, method, &uri, request).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} {method}: {body}");
        }
    }
    let other = create_tenant_api_key(&state, &b, "admin").await;
    let (status, body) = send(&state, &other, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The refusals changed nothing, and the other tenant has no limit. The
    // other setting of the tenant does not change the limit.
    let settings = format!("/v1/tenants/{a}/settings");
    let dirty = Some(json!({ "refuse_dirty_packages": true }));
    let (status, body) = send(&state, &admin, "PATCH", &settings, dirty).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = dal(&state).tenant_settings().get(&a).await.unwrap();
    assert_eq!(
        (stored.max_priority, stored.refuse_dirty_packages),
        (4, true)
    );
    let stored = dal(&state).tenant_settings().get(&b).await.unwrap();
    assert_eq!(stored.max_priority, 0);

    for (body, code) in [
        (json!({ "max_priority": 11 }), "invalid_priority"),
        (json!({ "max_priority": -1 }), "invalid_request"),
        (json!({}), "invalid_request"),
    ] {
        let (status, answer) = send(&state, &platform, "PUT", &uri, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["code"], code, "{answer}");
    }

    let (status, body) = send(&state, &platform, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["max_priority"], 0, "{body}");

    let set = audit_rows(&state, &platform, &a, "priority_limit.set").await;
    let ok: Vec<_> = set.iter().filter(|r| r["outcome"] == "ok").collect();
    assert_eq!(ok.len(), 1, "{set:?}");
    assert_eq!(ok[0]["detail"]["max_priority"], 4, "{set:?}");
    assert!(set.iter().any(|r| r["outcome"] == "denied"), "{set:?}");
    let cleared = audit_rows(&state, &platform, &a, "priority_limit.clear").await;
    assert!(cleared.iter().any(|r| r["outcome"] == "ok"), "{cleared:?}");
}

/// Puts a workflow that declares priority 2 in the runtime of `public`, as the
/// package `package` of a platform admin.
async fn load_package(state: &AppState, package: &str) {
    let task: Arc<dyn cloacina::Task> = Arc::new(Noop);
    let mut workflow = cloacina::Workflow::builder(package)
        .tenant("public")
        .priority(2)
        .add_task(task.clone())
        .expect("add task")
        .build()
        .expect("build workflow");
    workflow.set_package(package);
    let namespace = cloacina::TaskNamespace::new("public", package, package, "work");
    let runtime = state.runner.runtime();
    runtime.register_task(namespace, move || task.clone());
    runtime.register_workflow(package.to_string(), move || workflow.clone());
    let publisher = PrioritySetter {
        by: format!("key:{}", uuid::Uuid::new_v4()),
        role: "admin".to_string(),
    };
    dal(state)
        .priority_grants()
        .record(KIND_PACKAGE, package, &publisher, None)
        .await
        .expect("publisher");
}

/// The limit of the tenant holds a run of a platform admin. It also holds a run
/// that asks for nothing, when its workflow declares a better priority. The answer,
/// the audit record and the metric say so. The package writes one row for the
/// change, not one for each run.
#[tokio::test]
#[serial]
async fn the_limit_of_the_tenant_holds_a_run_and_the_server_says_so() {
    let state = test_state().await;
    let platform = create_test_api_key(&state).await;
    state
        .runner
        .set_priority_authority(Arc::new(PublisherLimit::with_lookup(
            "public",
            PrincipalLookup {
                admin: state.database.clone(),
                oidc_policy: state.oidc_policy.clone(),
            },
        )));
    let package = format!("t1813_{}", uuid::Uuid::new_v4().simple());
    load_package(&state, &package).await;
    let uri = format!("/v1/tenants/public/workflows/{package}/execute");
    let run = |priority: serde_json::Value| {
        let body = json!({ "context": {}, "priority": priority });
        send(&state, &platform, "POST", &uri, Some(body))
    };

    // No limit: the run gets what it asks for.
    dal(&state)
        .tenant_settings()
        .set_max_priority("public", 0)
        .await
        .unwrap();
    let (status, body) = run(json!(1)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["priority"], json!({ "asked": 1, "given": 1 }));
    assert!(body["priority_notice"].is_null(), "{body}");

    let (status, body) = send(
        &state,
        &platform,
        "PUT",
        &limit_path("public"),
        Some(json!({ "max_priority": 7 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let before = held_runs("public");
    let asked = run(json!(1)).await;
    let declared = run(serde_json::Value::Null).await;
    let again = run(serde_json::Value::Null).await;
    let worse = run(json!(9)).await;
    let trigger = format!("{package}_trigger");
    dal(&state)
        .schedule()
        .create(cloacina::models::schedule::NewSchedule::trigger(
            &trigger,
            &package,
            std::time::Duration::from_secs(3600),
        ))
        .await
        .expect("trigger");
    let fire_uri = format!("/v1/tenants/public/triggers/{trigger}/fire");
    let fired = send(&state, &platform, "POST", &fire_uri, Some(json!({}))).await;
    let held = held_runs("public") - before;
    // An assertion below can fail: first remove the limit for the other tests.
    dal(&state)
        .tenant_settings()
        .set_max_priority("public", 0)
        .await
        .unwrap();

    for ((status, body), asked) in [(&asked, 1), (&declared, 2), (&again, 2)] {
        assert_eq!(*status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["priority"], json!({ "asked": asked, "given": 7 }));
        let notice = body["priority_notice"].as_str().expect("a notice");
        assert!(notice.contains("tenant 'public'"), "{notice}");
    }
    assert_eq!(worse.1["priority"], json!({ "asked": 9, "given": 9 }));
    assert!(worse.1["priority_notice"].is_null(), "{}", worse.1);
    assert_eq!(held, 4, "each held run counts");
    assert_eq!(fired.0, StatusCode::OK, "{}", fired.1);
    let notice = &fired.1["executions"][0]["priority_notice"];
    assert!(
        notice
            .as_str()
            .is_some_and(|n| n.contains("tenant 'public'"))
    );
    let fires = audit_rows(&state, &platform, "public", "trigger.fire").await;
    let row = fires
        .iter()
        .find(|r| r["target"] == trigger.as_str())
        .expect("the row of the fire");
    assert_eq!(row["detail"]["priority_lowered"], true, "{row}");
    assert_eq!(&row["detail"]["priority_notices"][&package], notice);

    let runs = audit_rows(&state, &platform, "public", "workflow.run").await;
    let row = runs
        .iter()
        .find(|r| r["detail"]["execution_id"] == asked.1["execution_id"])
        .expect("the row of the run");
    assert_eq!(row["detail"]["priority_lowered"], true, "{row}");
    assert_eq!(row["detail"]["priority_notice"], asked.1["priority_notice"]);

    let changes: Vec<_> = audit_rows(&state, &platform, "public", "priority.held")
        .await
        .into_iter()
        .filter(|r| r["target"] == package.as_str())
        .collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0]["detail"]["tenant_limit"], 7, "{changes:?}");
    assert_eq!(changes[0]["detail"]["priority_given"], 7, "{changes:?}");
}

/// An instance shows the priority that its runs get under the limit of the
/// tenant, and says that the tenant has the limit.
#[tokio::test]
#[serial]
async fn an_instance_shows_the_limit_of_its_tenant() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1813", "inst").await;
    let admin = create_tenant_api_key(&state, &tenant, "admin").await;
    dal(&state)
        .tenant_settings()
        .set_max_priority(&tenant, 6)
        .await
        .unwrap();
    let (status, body) = send(
        &state,
        &admin,
        "POST",
        &format!("/v1/tenants/{tenant}/workflows/orders/instances"),
        Some(json!({ "instance_name": "nightly", "priority": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["priority"], json!({ "asked": 1, "given": 6 }));
    let notice = body["priority_notice"].as_str().expect("a notice");
    assert!(notice.contains(&format!("tenant '{tenant}'")), "{notice}");
    let rows = audit_rows(&state, &admin, &tenant, "instance.create").await;
    assert_eq!(
        rows[0]["detail"]["priority_notice"],
        body["priority_notice"]
    );
}

/// Migration 121 on a schema with the settings that 0.15.0 wrote: each tenant
/// keeps its setting and has no limit. The down migration keeps the setting.
#[test]
#[serial]
fn migration_121_gives_each_stored_tenant_no_limit() {
    #[derive(QueryableByName, Debug, PartialEq)]
    struct Row {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        refuse_dirty_packages: bool,
        #[diesel(sql_type = diesel::sql_types::SmallInt)]
        max_priority: i16,
    }

    let schema = format!("t1813_old_{}", uuid::Uuid::new_v4().simple());
    let mut conn = diesel::pg::PgConnection::establish(TEST_DB_URL).expect("connect");
    conn.batch_execute(&format!(
        "CREATE SCHEMA {schema}; SET search_path TO {schema};"
    ))
    .expect("schema");
    conn.applied_migrations().expect("migrations table");
    let (old, new): (Vec<_>, Vec<_>) = all_migrations()
        .into_iter()
        .partition(|m| m.name().version().to_string().as_str() < "121");
    for migration in &old {
        conn.run_migration(migration.as_ref()).expect("older");
    }
    conn.batch_execute(
        "INSERT INTO tenant_settings (tenant_id, refuse_dirty_packages) VALUES ('acme', true)",
    )
    .expect("row of 0.15.0");

    let migration = new
        .iter()
        .find(|m| m.name().version().to_string() == "121")
        .expect("migration 121");
    conn.run_migration(migration.as_ref()).expect("up");
    let rows: Vec<Row> =
        diesel::sql_query("SELECT refuse_dirty_packages, max_priority FROM tenant_settings")
            .load(&mut conn)
            .expect("rows");
    assert_eq!(
        rows,
        [Row {
            refuse_dirty_packages: true,
            max_priority: 0
        }]
    );
    assert!(
        conn.batch_execute("UPDATE tenant_settings SET max_priority = 11")
            .is_err()
    );
    conn.revert_migration(migration.as_ref()).expect("down");
    conn.run_migration(migration.as_ref()).expect("up again");

    conn.batch_execute(&format!(
        "DROP SCHEMA {schema} CASCADE; DROP ROLE IF EXISTS \"{}\";",
        build_role(&schema)
    ))
    .expect("drop schema");
}
