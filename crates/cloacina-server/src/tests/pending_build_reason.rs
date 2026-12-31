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

//! The `pending_reason` of a package on a server that starts the builds
//! itself (CLOACINA-T-1623), from the upload to the answer of the route. The
//! build pass runs on the rows of the tenant in Postgres, with an actuator
//! that starts no Job.

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use diesel::prelude::*;

use super::build_retry::OneTenant;
use super::package_build_limits::{clean_up, make_tenant, policy, upload};
use crate::actuator::builds::{BuildPass, BuildStart, DalBuildRows, LiveBuild};
use crate::actuator::{ActuatorError, FleetActuator, ReconcileOutcome};

/// An actuator whose starts fail while `broken` is true.
struct Starts {
    broken: AtomicBool,
}

#[async_trait]
impl FleetActuator for Starts {
    async fn reconcile(&self, _: &str, desired: u32) -> Result<ReconcileOutcome, ActuatorError> {
        Ok(ReconcileOutcome {
            running: desired,
            ..Default::default()
        })
    }
    fn max_builds(&self) -> Option<u32> {
        Some(16)
    }
    async fn list_builds(&self) -> Result<Vec<LiveBuild>, ActuatorError> {
        Ok(Vec::new())
    }
    async fn start_build(&self, _: &BuildStart) -> Result<(), ActuatorError> {
        if self.broken.load(Ordering::Relaxed) {
            return Err(ActuatorError::Substrate(
                "namespace cloacina-tenant-acme: quota exceeded".to_string(),
            ));
        }
        Ok(())
    }
    async fn delete_build(&self, _: &LiveBuild) -> Result<(), ActuatorError> {
        Ok(())
    }
    async fn remove_old_compilers(&self, _: &str) -> Result<(), ActuatorError> {
        Ok(())
    }
    fn kind(&self) -> &'static str {
        "fake"
    }
}

/// Moves the time `column` of the packages of the tenant 5 minutes back.
async fn age(state: &AppState, tenant: &str, column: &str) {
    let sql = format!(
        "UPDATE \"{tenant}\".workflow_packages SET {column} = {column} - INTERVAL '5 minutes'"
    );
    let conn = state.database.get_postgres_connection().await.unwrap();
    conn.interact(move |conn| diesel::sql_query(sql).execute(conn))
        .await
        .unwrap()
        .expect("age the row");
}

/// The build status and the reason, as `package inspect` reads them.
async fn detail(state: &AppState, tenant: &str, token: &str, id: &str) -> (String, Option<String>) {
    let req = axum::http::Request::builder()
        .uri(format!("/v1/tenants/{tenant}/workflows/{id}"))
        .header("Authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, body) = send_request(build_router(state.clone()), req).await;
    assert_eq!(status, StatusCode::OK, "body: {body:?}");
    (
        body["build_status"].as_str().unwrap().to_string(),
        body["pending_reason"].as_str().map(str::to_string),
    )
}

#[tokio::test]
#[serial]
async fn a_package_that_waits_for_a_build_of_the_server_says_why() {
    let mut state = test_state().await;
    state.build_policy = Some(policy());
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let tenant = make_tenant(&cleanup, &state).await;
    let bytes = std::fs::read(fixture_path("python-workflow.cloacina")).unwrap();
    let (status, body) = upload(&state, &tenant, &token, &bytes).await;
    assert_eq!(status, StatusCode::CREATED, "body: {body:?}");
    let id = body["package_id"].as_str().expect("package_id").to_string();

    let pass = BuildPass::new(Arc::new(OneTenant {
        rows: DalBuildRows::new(state.database.clone(), state.tenant_databases.clone()),
        tenant: tenant.clone(),
    }))
    .with_waits(state.build_waits.clone());
    let actuator = Starts {
        broken: AtomicBool::new(true),
    };

    // No reason in the first minute. Then no build was started.
    let fresh = detail(&state, &tenant, &token, &id).await;
    age(&state, &tenant, "created_at").await;
    let never_started = detail(&state, &tenant, &token, &id).await;

    // Each start fails. The row is `building` after a try, and the next tick
    // puts it back to `pending`. No build runs.
    pass.run(&actuator).await;
    let start_fails = detail(&state, &tenant, &token, &id).await;
    pass.run(&actuator).await;
    let put_back = detail(&state, &tenant, &token, &id).await;
    pass.run(&actuator).await;
    let fails_again = detail(&state, &tenant, &token, &id).await;
    pass.run(&actuator).await;

    // The build starts. It reported a moment ago, then not for 5 minutes.
    actuator.broken.store(false, Ordering::Relaxed);
    pass.run(&actuator).await;
    let started = detail(&state, &tenant, &token, &id).await;
    age(&state, &tenant, "build_claimed_at").await;
    let silent = detail(&state, &tenant, &token, &id).await;

    clean_up(&state, &tenant).await;

    assert_eq!(fresh, ("pending".to_string(), None));
    assert_eq!(never_started.0, "pending");
    let reason = never_started.1.expect("a reason");
    assert!(
        reason.contains("the server has not started the build of this package in 5 minutes"),
        "{reason}"
    );
    for (got, status, tries) in [
        (start_fails, "building", "tried 1 time to start"),
        (put_back, "pending", "tried 1 time to start"),
        (fails_again, "building", "tried 2 times to start"),
    ] {
        assert_eq!(got.0, status);
        let reason = got.1.expect("a reason");
        assert!(reason.contains(tries), "{reason}");
        assert!(
            !reason.contains("quota"),
            "no detail of the cluster: {reason}"
        );
    }
    assert_eq!(started, ("building".to_string(), None));
    assert_eq!(silent.0, "building");
    let reason = silent.1.expect("a reason");
    assert!(
        reason.contains("the build has not reported for 5 minutes"),
        "{reason}"
    );
}
