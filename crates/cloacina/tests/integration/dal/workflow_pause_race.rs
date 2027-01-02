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

//! A pause or a resume of a workflow at the moment when a new version of it
//! comes into service (CLOACINA-T-1698). One of the two writes is held open,
//! the other one starts and waits for it.

use super::execution_status_race::{on_each_database, while_held};
use crate::scheduler::paused_workflow::{build, registry, upload};

const WORKFLOW: &str = "pause-race";

/// The change to version 2, as the end of its build writes it, for a workflow
/// that was paused before.
const CHANGE_TO_VERSION_2: &[&str] = &[
    "UPDATE workflow_packages SET superseded = TRUE WHERE version = '1.0.0'",
    "UPDATE workflow_packages SET build_status = 'success', paused = TRUE WHERE version = '2.0.0'",
];

#[tokio::test]
async fn a_resume_during_the_change_of_the_version_goes_to_the_new_one() {
    on_each_database(async |backend, dal| {
        let registry = registry(&dal);
        let first = upload(&dal, WORKFLOW, "1.0.0").await;
        build(&dal, first).await;
        registry.set_workflow_paused(WORKFLOW, true).await.unwrap();
        let second = upload(&dal, WORKFLOW, "2.0.0").await;

        let resumed = while_held(
            &dal,
            CHANGE_TO_VERSION_2,
            registry.set_workflow_paused(WORKFLOW, false),
        )
        .await
        .unwrap();

        assert_eq!(resumed, Some(second), "[{backend}]");
        let paused = registry.is_workflow_paused(WORKFLOW).await.unwrap();
        assert!(!paused, "[{backend}] the resume is lost");
    })
    .await;
}

#[tokio::test]
async fn a_change_of_the_version_sees_a_resume_that_came_first() {
    on_each_database(async |backend, dal| {
        let registry = registry(&dal);
        let first = upload(&dal, WORKFLOW, "1.0.0").await;
        build(&dal, first).await;
        registry.set_workflow_paused(WORKFLOW, true).await.unwrap();
        let second = upload(&dal, WORKFLOW, "2.0.0").await;
        let claimed = registry.claim_next_build().await.unwrap().unwrap();
        assert_eq!(claimed.id, second);

        let built = while_held(
            &dal,
            &["UPDATE workflow_packages SET paused = FALSE WHERE version = '1.0.0'"],
            registry.mark_build_success(second, Vec::new()),
        )
        .await;

        built.unwrap_or_else(|e| panic!("[{backend}] the build is lost: {e}"));
        let paused = registry.is_workflow_paused(WORKFLOW).await.unwrap();
        assert!(!paused, "[{backend}] the resume is lost");
    })
    .await;
}
