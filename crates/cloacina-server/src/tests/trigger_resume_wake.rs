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

//! A resume of a schedule wakes the cron loop (CLOACINA-T-1712). The loop does
//! not count a paused schedule, so it sleeps up to 30 s when no other schedule
//! is due. These tests need Postgres, like the other router tests.

use super::replica_package_load::{Published, WORKFLOW, workflow_document};
use super::support::tenant_database;
use super::*;

use cloacina::dal::DAL;
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::models::schedule::NewSchedule;

/// A schedule comes due during its pause. After the resume its run starts at
/// once, and one run only: the catch-up policy is `skip`.
#[tokio::test]
#[serial]
async fn a_schedule_that_is_due_at_its_resume_starts_at_once() {
    let cleanup = Cleanup::new();
    let published = Published::new(&cleanup, Some(workflow_document())).await;
    let dal = DAL::new(tenant_database(&published.tenant));
    // Each new year: the only due time in this test is the one below.
    let mut row = NewSchedule::cron(
        WORKFLOW,
        "0 0 1 1 *",
        UniversalTimestamp(chrono::Utc::now() - chrono::Duration::hours(1)),
    );
    row.enabled = Some(cloacina::database::universal_types::UniversalBool::new(
        false,
    ));
    let schedule = dal.schedule().create(row).await.expect("schedule");
    dal.schedule().pause(schedule.id).await.expect("pause");
    dal.schedule().enable(schedule.id).await.expect("enable");
    let loaded = published.execute(&published.replica_b).await;
    // Longer than each other tick of the scheduler.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let fires = async || {
        dal.schedule_execution()
            .list_by_schedule(schedule.id, 10, 0)
            .await
            .expect("the fires")
            .len()
    };
    let in_the_pause = fires().await;

    let (status, body) = published
        .post_to_b(&format!("triggers/{}/resume", schedule.id.0))
        .await;
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    let after_the_resume = fires().await;
    published.stop().await;

    assert_eq!(loaded.0, StatusCode::ACCEPTED, "{}", loaded.1);
    assert_eq!(in_the_pause, 0, "a paused schedule fired");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(after_the_resume, 1, "the due fire did not start");
}
