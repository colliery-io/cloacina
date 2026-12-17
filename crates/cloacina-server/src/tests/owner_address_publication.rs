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

//! CLOACINA-T-1456: the reactor ownership of a replica publishes its owner
//! address after a won claim and removes it on a release. A release removes
//! only the row of this replica, never the row of a next owner. Without a
//! publication, a claim writes no row. These tests need Postgres, like the
//! other router tests.

use super::*;
use cloacina::computation_graph::reactor_ownership::{
    AddressPublication, OwnershipSession, PostgresOwnership, ReactorId, ReactorOwnership,
};

const OUR_ADDRESS: &str = "http://192.0.2.10:8080";
const NEXT_OWNER_ADDRESS: &str = "http://192.0.2.11:8080";

fn reactor() -> ReactorId {
    ReactorId::new(
        Some("public"),
        format!("t1456-{}", uuid::Uuid::new_v4().simple()),
    )
}

async fn lookup(state: &AppState, id: &ReactorId) -> Option<String> {
    cloacina::dal::unified::DAL::new(state.database.clone())
        .reactor_owner_addresses()
        .lookup(id.tenant.as_deref(), &id.name)
        .await
        .expect("lookup")
}

async fn publishing_ownership(state: &AppState) -> PostgresOwnership {
    let session = OwnershipSession::connect(&state.database)
        .await
        .expect("ownership session");
    PostgresOwnership::new(session).with_publication(AddressPublication {
        dal: cloacina::dal::unified::DAL::new(state.database.clone()),
        advertised_address: OUR_ADDRESS.to_string(),
    })
}

#[tokio::test]
#[serial]
async fn a_won_claim_publishes_the_address_and_a_release_removes_it() {
    let state = test_state().await;
    let ownership = publishing_ownership(&state).await;
    let id = reactor();

    assert!(ownership.claim(&id).await.expect("claim"));
    assert_eq!(lookup(&state, &id).await.as_deref(), Some(OUR_ADDRESS));

    ownership.release(&id).await.expect("release");
    assert_eq!(lookup(&state, &id).await, None);
}

#[tokio::test]
#[serial]
async fn a_release_keeps_the_address_of_the_next_owner() {
    let state = test_state().await;
    let ownership = publishing_ownership(&state).await;
    let id = reactor();

    assert!(ownership.claim(&id).await.expect("claim"));
    // The next owner overwrites the row.
    cloacina::dal::unified::DAL::new(state.database.clone())
        .reactor_owner_addresses()
        .publish(id.tenant.as_deref(), &id.name, NEXT_OWNER_ADDRESS)
        .await
        .expect("publish of the next owner");

    ownership.release(&id).await.expect("release");
    assert_eq!(
        lookup(&state, &id).await.as_deref(),
        Some(NEXT_OWNER_ADDRESS)
    );

    cloacina::dal::unified::DAL::new(state.database.clone())
        .reactor_owner_addresses()
        .remove_if_ours(id.tenant.as_deref(), &id.name, NEXT_OWNER_ADDRESS)
        .await
        .expect("clean up");
}

#[tokio::test]
#[serial]
async fn without_a_publication_a_claim_writes_no_address() {
    let state = test_state().await;
    let session = OwnershipSession::connect(&state.database)
        .await
        .expect("ownership session");
    let ownership = PostgresOwnership::new(session);
    let id = reactor();

    assert!(ownership.claim(&id).await.expect("claim"));
    assert_eq!(lookup(&state, &id).await, None);
    ownership.release(&id).await.expect("release");
}
