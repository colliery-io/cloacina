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

//! The event clean-up of one tenant (CLOACINA-T-1223), on Postgres.
//! `cloacinactl admin cleanup-events --tenant <name>` opens the pool of
//! [`cloacina::database::open_tenant_database`] and deletes the old events
//! there. The tests of the CLI run with no database. Thus this test is here,
//! with the other tenant tests.

use super::*;

use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::database::{DatabaseAdmin, TenantConfig};
use diesel::connection::SimpleConnection;
use diesel::prelude::*;

#[derive(QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

fn unique(label: &str) -> String {
    format!(
        "t1223_{label}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

async fn make_tenant(cleanup: &Cleanup, admin: &DatabaseAdmin, label: &str) -> String {
    let name = cleanup.tenant(&unique(label));
    admin
        .create_tenant(TenantConfig {
            schema_name: name.clone(),
            username: name.clone(),
            password: String::new(),
        })
        .await
        .expect("create tenant");
    name
}

/// One execution with one event 100 days old, in the schema of the tenant.
fn add_old_event(conn: &mut PgConnection, tenant: &str) {
    conn.batch_execute(&format!(
        "INSERT INTO \"{tenant}\".workflow_executions \
           (id, workflow_name, workflow_version, status, started_at, recovery_attempts, \
            created_at, updated_at) \
         VALUES (gen_random_uuid(), 't1223', '1', 'Completed', now() - interval '100 days', 0, \
                 now() - interval '100 days', now() - interval '100 days'); \
         INSERT INTO \"{tenant}\".execution_events (id, workflow_execution_id, event_type, created_at) \
         SELECT gen_random_uuid(), id, 'task_completed', now() - interval '100 days' \
         FROM \"{tenant}\".workflow_executions WHERE workflow_name = 't1223';"
    ))
    .expect("add an old event");
}

fn event_count(conn: &mut PgConnection, tenant: &str) -> i64 {
    diesel::sql_query(format!(
        "SELECT COUNT(*) AS n FROM \"{tenant}\".execution_events"
    ))
    .get_result::<Count>(conn)
    .expect("count events")
    .n
}

/// Two tenants with an old event each. The clean-up of one tenant deletes its
/// event and leaves the event of the other tenant.
#[tokio::test]
#[serial]
async fn the_cleanup_of_one_tenant_leaves_the_other() {
    let cleanup = Cleanup::new();
    let admin_db = cloacina::Database::new(TEST_DB_URL, "cloacina", 2);
    let admin = DatabaseAdmin::new(admin_db.clone());
    let cleaned = make_tenant(&cleanup, &admin, "cleaned").await;
    let kept = make_tenant(&cleanup, &admin, "kept").await;

    let mut conn = PgConnection::establish(TEST_DB_URL).expect("connect");
    add_old_event(&mut conn, &cleaned);
    add_old_event(&mut conn, &kept);

    let cutoff = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::days(90));
    let outcome = async {
        let db = cloacina::database::open_tenant_database(TEST_DB_URL, &cleaned, 2)
            .map_err(|e| format!("open: {e}"))?;
        let dal = cloacina::dal::DAL::new(db.clone());
        let counted = dal
            .execution_event()
            .count_older_than(cutoff)
            .await
            .map_err(|e| format!("count: {e}"))?;
        let deleted = dal
            .execution_event()
            .delete_older_than(cutoff)
            .await
            .map_err(|e| format!("delete: {e}"))?;
        db.close();
        Ok::<_, String>((counted, deleted))
    }
    .await;
    let left_cleaned = event_count(&mut conn, &cleaned);
    let left_kept = event_count(&mut conn, &kept);
    drop(conn);
    for tenant in [&cleaned, &kept] {
        let _ = admin.remove_tenant(tenant, tenant).await;
    }
    admin_db.close();

    let (counted, deleted) = outcome.expect("clean-up");
    assert_eq!(counted, 1, "the dry run counts the tenant's one old event");
    assert_eq!(deleted, 1, "the tenant's one old event is deleted");
    assert_eq!(left_cleaned, 0, "the cleaned tenant has no event");
    assert_eq!(left_kept, 1, "the other tenant keeps its event");
}
