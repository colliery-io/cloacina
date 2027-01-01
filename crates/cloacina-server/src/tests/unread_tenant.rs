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

//! A tenant whose database the server cannot read is not a tenant with no work
//! (CLOACINA-T-1791), on Postgres.

use super::*;

use cloacina::database::{DatabaseAdmin, TenantConfig};
use diesel::prelude::*;

use crate::actuator::builds::{BuildRows, DalBuildRows};

/// Runs one statement on the admin database.
async fn run_sql(db: &cloacina::Database, sql: String) {
    let conn = db.get_postgres_connection().await.expect("connection");
    conn.interact(move |c| diesel::sql_query(sql).execute(c))
        .await
        .expect("interact")
        .expect("sql");
}

/// The table of the builds of one tenant is away. The build pass and the
/// Operations view of that tenant say that they do not know its builds.
#[tokio::test]
#[serial]
async fn a_tenant_that_cannot_be_read_is_not_idle() {
    let cleanup = Cleanup::new();
    let state = test_state().await;
    let admin_db = state.database.clone();
    let admin = DatabaseAdmin::new(admin_db.clone());
    let tenant = cleanup.tenant(&format!(
        "t1791_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    admin
        .create_tenant(TenantConfig {
            schema_name: tenant.clone(),
            username: tenant.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");
    let rows = DalBuildRows::new(admin_db.clone(), state.tenant_databases.clone());

    let queues = rows.queues().await.expect("queues");
    assert!(queues.read.iter().any(|(t, _)| *t == tenant));
    let mut good = crate::ops_metrics::gather(&state, Some(&tenant), None)
        .await
        .expect("a snapshot of a tenant that reads");
    assert!(good.server.ready, "{good:?}");

    run_sql(
        &admin_db,
        format!("ALTER TABLE \"{tenant}\".workflow_packages RENAME TO workflow_packages_away"),
    )
    .await;
    let queues = rows.queues().await.expect("queues");
    assert!(
        queues.unread.contains(&tenant),
        "the tenant is named as not read"
    );
    assert!(!queues.read.iter().any(|(t, _)| *t == tenant));

    // No snapshot before: there is nothing true to show.
    let none = crate::ops_metrics::gather(&state, Some(&tenant), None).await;
    assert!(none.is_none(), "{none:?}");
    // The parts that cannot be read keep their last values.
    good.compiler.status = "building".to_string();
    good.compiler.building = 3;
    good.reconciler.failed = 2;
    let kept = crate::ops_metrics::gather(&state, Some(&tenant), Some(&good))
        .await
        .expect("the last values");
    assert_eq!(kept.compiler.building, 3);
    assert_eq!(kept.reconciler.failed, 2);

    let _ = admin.remove_tenant(&tenant, &tenant).await;
}

/// The database of a tenant does not open. Its Operations view does not get
/// the numbers of the admin schema, which are those of `public`.
#[tokio::test]
#[serial]
async fn a_tenant_with_no_database_does_not_get_the_numbers_of_public() {
    let state = test_state().await;
    let tenant = "not a schema";
    let none = crate::ops_metrics::gather(&state, Some(tenant), None).await;
    assert!(none.is_none(), "{none:?}");

    let mut last = crate::ops_metrics::gather(&state, None, None)
        .await
        .expect("the admin view");
    last.compiler.pending = 987_654;
    let kept = crate::ops_metrics::gather(&state, Some(tenant), Some(&last))
        .await
        .expect("the last values");
    assert_eq!(kept.compiler.pending, 987_654);
    assert!(!kept.server.ready);
    assert_eq!(kept.server.reason.as_deref(), Some("database unreachable"));
}
