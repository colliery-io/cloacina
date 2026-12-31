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

//! CLOACINA-T-1726: the retention loop and the watch of the tenants file end a
//! step that gets no answer. Without a limit, the loop stops and keeps its
//! advisory lock.

use super::support::{file, make_state_tenant};
use super::*;

use std::time::Duration;

use crate::autoscaler::limit::{NO_ANSWER, StepLimit};
use crate::tenants_file::reconcile::Outcome;
use crate::tenants_file::watch::{Watch, read_and_apply};

/// The limit of a step in these tests.
const LIMIT: Duration = Duration::from_secs(1);
/// The time after which a test fails, not hangs.
const HANG: Duration = Duration::from_secs(120);

/// Runs `work` while a different connection holds a lock on `table` that no
/// other statement can share.
async fn while_locked<T>(state: &AppState, table: String, work: impl Future<Output = T>) -> T {
    use diesel::connection::SimpleConnection;
    let conn = state.database.get_postgres_connection().await.unwrap();
    conn.interact(move |conn| conn.batch_execute(&format!("BEGIN; LOCK TABLE {table}")))
        .await
        .unwrap()
        .expect("lock the table");
    let out = work.await;
    conn.interact(|conn| conn.batch_execute("ROLLBACK"))
        .await
        .unwrap()
        .expect("give the lock back");
    out
}

#[tokio::test]
#[serial]
async fn a_retention_step_with_no_answer_ends_at_its_limit() {
    let state = test_state().await;
    let cleanup = role_cleanup::Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1726", "retention").await;
    let limit = StepLimit::of_loop("retention", LIMIT);

    let config = crate::retention::RetentionConfig::default();
    let pass = crate::retention::run_pass(&state, &config, &limit);
    let pass = tokio::time::timeout(HANG, pass);
    let ended = while_locked(&state, format!("{tenant}.task_attempt_outputs"), pass).await;

    assert!(ended.is_ok(), "the pass ends while the table is locked");
    let mut order = vec![tenant.as_str(), "public"];
    limit.start_pass(&mut order, |t| t);
    assert_eq!(order, ["public", tenant.as_str()], "the tenant goes last");
}

#[tokio::test]
#[serial]
async fn a_step_of_the_tenants_file_with_no_answer_ends_at_its_limit() {
    let state = test_state().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("tenants.yaml");
    // A content of its own: the database has no such file applied.
    std::fs::write(&path, format!("# {}\n{}", uuid::Uuid::new_v4(), file(""))).unwrap();
    let mut watch = Watch::with_limit(LIMIT);

    let pass = tokio::time::timeout(HANG, read_and_apply(&state, &path, &mut watch));
    let ended = while_locked(&state, "tenant_declarations".to_string(), pass).await;

    let outcome = ended.expect("the pass ends").expect("read the file");
    let Some(Outcome::Failed(report)) = outcome else {
        panic!("the next read tries the file again: {outcome:?}");
    };
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert!(report.failed[0].1.contains(NO_ANSWER), "{report:?}");
}
