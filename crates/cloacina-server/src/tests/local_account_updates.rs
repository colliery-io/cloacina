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

//! CLOACINA-T-1456: `set_status` and `set_password` of the local account DAL
//! change one account of one tenant. An id of another tenant, or an unknown
//! id, changes no row. These tests need Postgres, like the other router tests.

use super::*;
use cloacina_service_dal::ServiceDal;
use cloacina_service_dal::{LocalAccount, LoginOutcome};

const PASSWORD: &str = "correct-horse-battery-staple";

/// A local account of `tenant` with a unique username (the test database
/// persists across runs).
async fn account(state: &AppState, tenant: &str) -> LocalAccount {
    let username = format!("t1456-{}", uuid::Uuid::new_v4().simple());
    cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .create(&username, PASSWORD, Some(tenant), "read")
        .await
        .expect("create local account")
}

async fn status_of(state: &AppState, id: uuid::Uuid) -> String {
    cloacina::dal::DAL::new(state.database.clone())
        .local_accounts()
        .get_by_id(id)
        .await
        .expect("get account")
        .expect("the account exists")
        .status
}

async fn logs_in(state: &AppState, username: &str, password: &str, tenant: &str) -> bool {
    matches!(
        cloacina::dal::DAL::new(state.database.clone())
            .local_accounts()
            .authenticate(username, password, Some(tenant))
            .await
            .expect("authenticate"),
        LoginOutcome::Ok(_)
    )
}

#[tokio::test]
#[serial]
async fn set_status_changes_one_account_of_its_tenant() {
    let state = test_state().await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let accounts = dal.local_accounts();
    let target = account(&state, "public").await;
    let other_tenant = format!("t1456_{}", uuid::Uuid::new_v4().simple());
    let other = account(&state, &other_tenant).await;

    assert!(
        accounts
            .set_status(target.id, "public", "disabled")
            .await
            .expect("set status")
    );
    assert_eq!(status_of(&state, target.id).await, "disabled");
    assert_eq!(status_of(&state, other.id).await, "active");

    // An id of another tenant matches no row.
    assert!(
        !accounts
            .set_status(other.id, "public", "disabled")
            .await
            .expect("set status")
    );
    assert_eq!(status_of(&state, other.id).await, "active");

    // An unknown id matches no row.
    assert!(
        !accounts
            .set_status(uuid::Uuid::new_v4(), "public", "disabled")
            .await
            .expect("set status")
    );

    assert!(
        accounts
            .set_status(target.id, "public", "active")
            .await
            .expect("set status")
    );
    assert_eq!(status_of(&state, target.id).await, "active");
}

#[tokio::test]
#[serial]
async fn set_password_changes_one_account_of_its_tenant() {
    let state = test_state().await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let accounts = dal.local_accounts();
    let target = account(&state, "public").await;
    let other_tenant = format!("t1456_{}", uuid::Uuid::new_v4().simple());
    let other = account(&state, &other_tenant).await;
    let new_password = "a-new-password-for-t1456";

    assert!(
        accounts
            .set_password(target.id, "public", new_password)
            .await
            .expect("set password")
    );
    assert!(logs_in(&state, &target.username, new_password, "public").await);
    assert!(!logs_in(&state, &target.username, PASSWORD, "public").await);

    // An id of another tenant matches no row: its password stays.
    assert!(
        !accounts
            .set_password(other.id, "public", new_password)
            .await
            .expect("set password")
    );
    assert!(logs_in(&state, &other.username, PASSWORD, &other_tenant).await);
    assert!(!logs_in(&state, &other.username, new_password, &other_tenant).await);

    // An unknown id matches no row.
    assert!(
        !accounts
            .set_password(uuid::Uuid::new_v4(), "public", new_password)
            .await
            .expect("set password")
    );
}
