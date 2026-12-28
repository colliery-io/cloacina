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

//! CLOACINA-T-1488: an agent renews its API key with no restart. These tests
//! need Postgres, like the other router tests.

use super::support::send;
use super::*;

use crate::actuator::AgentKeyExpiry;
use crate::actuator::docker::{DalKeyMinter, KeyMinter, renew_agent_key};
use cloacina_fleet_protocol::AGENT_PROTOCOL_VERSION;
use cloacina_service_dal::api_keys::ApiKeyInfo;
use serde_json::json;

/// A key of role `agent` of the tenant `public` with `days` left. Gives its
/// plaintext and its row.
async fn agent_key(state: &AppState, name: &str, days: i64) -> (String, ApiKeyInfo) {
    let (plaintext, hash) = cloacina::security::api_keys::generate_api_key();
    let info = cloacina::dal::DAL::new(state.database.clone())
        .api_keys()
        .create_key_expiring(
            &hash,
            name,
            Some("public"),
            false,
            "agent",
            Some(chrono::Utc::now() + chrono::Duration::days(days)),
        )
        .await
        .unwrap();
    (plaintext, info)
}

/// The name that the actuator gives a key.
fn actuator_name() -> String {
    format!("agent:public:{}", uuid::Uuid::new_v4())
}

async fn register(state: &AppState, key: &str, agent_id: &str) -> StatusCode {
    let body = json!({
        "protocol_version": AGENT_PROTOCOL_VERSION,
        "agent_version": cloacina_api_types::version::RELEASE,
        "agent_id": agent_id,
        "target_triple": "any-triple",
        "max_concurrency": 1,
        "capabilities": [],
    });
    send(state, key, "POST", "/v1/agent/register", Some(body))
        .await
        .0
}

async fn heartbeat(state: &AppState, key: &str, agent_id: &str) -> (StatusCode, serde_json::Value) {
    let body = json!({
        "protocol_version": AGENT_PROTOCOL_VERSION,
        "agent_id": agent_id,
        "in_flight": 1,
        "available_capacity": 0,
    });
    send(state, key, "POST", "/v1/agent/heartbeat", Some(body)).await
}

async fn renew(state: &AppState, key: &str, agent_id: &str) -> (StatusCode, serde_json::Value) {
    let body = json!({ "protocol_version": AGENT_PROTOCOL_VERSION, "agent_id": agent_id });
    send(state, key, "POST", "/v1/agent/key", Some(body)).await
}

#[tokio::test]
#[serial]
async fn an_agent_with_a_due_key_renews_it_and_keeps_its_id() {
    let state = test_state().await;
    let agent = format!("renews-{}", uuid::Uuid::new_v4());
    let (old, _) = agent_key(&state, &actuator_name(), 9).await;
    assert_eq!(register(&state, &old, &agent).await, StatusCode::OK);

    let (status, answer) = heartbeat(&state, &old, &agent).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["renew_key"], true, "{answer}");

    let (status, answer) = renew(&state, &old, &agent).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let new = answer["api_key"].as_str().unwrap().to_string();
    assert_ne!(new, old);

    // Both keys hold the agent: a report under each is from its holder.
    for key in [&new, &old] {
        assert_eq!(heartbeat(&state, key, &agent).await.0, StatusCode::OK);
    }
    // The new key is not due.
    let (_, answer) = heartbeat(&state, &new, &agent).await;
    assert!(answer.get("renew_key").is_none(), "{answer}");
    // After a lost socket, the agent registers and opens its socket with the
    // new key, on any replica.
    assert_eq!(register(&state, &new, &agent).await, StatusCode::OK);
    let (status, ticket) = send(&state, &new, "POST", "/v1/auth/ws-ticket", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{ticket}");
    let auth = state
        .ws_tickets
        .consume(ticket["ticket"].as_str().unwrap())
        .await
        .expect("the ticket");
    let owner = state.agent_registry.agent_owner(&agent).await.unwrap();
    assert_eq!(
        crate::routes::agent::principal_of(&auth)
            .may_subscribe(&format!("agent:{agent}"), owner.as_ref()),
        Ok(())
    );

    // Another key of the actuator does not hold the agent.
    let (other, _) = agent_key(&state, &actuator_name(), 9).await;
    assert_eq!(
        heartbeat(&state, &other, &agent).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(renew(&state, &other, &agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(register(&state, &other, &agent).await, StatusCode::CONFLICT);
}

/// A key that is not due, and a key that a person made, do not renew.
#[tokio::test]
#[serial]
async fn only_a_due_key_of_the_actuator_renews() {
    let state = test_state().await;
    for (name, days) in [(actuator_name(), 11), ("by-hand".to_string(), 9)] {
        let agent = format!("keeps-{}", uuid::Uuid::new_v4());
        let (key, _) = agent_key(&state, &name, days).await;
        assert_eq!(register(&state, &key, &agent).await, StatusCode::OK);
        let (_, answer) = heartbeat(&state, &key, &agent).await;
        assert!(answer.get("renew_key").is_none(), "{name}: {answer}");
        let (status, answer) = renew(&state, &key, &agent).await;
        assert_eq!(status, StatusCode::CONFLICT, "{name}: {answer}");
        assert_eq!(answer["code"], "agent_key_not_due");
    }
}

/// A revoke of the first key takes the keys renewed from it, also those of a
/// second renewal. Without that, a stolen key outlives its revoke.
#[tokio::test]
#[serial]
async fn a_revoke_takes_the_renewed_keys_too() {
    let state = test_state().await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let rule = AgentKeyExpiry::default();
    let (_, first) = agent_key(&state, &actuator_name(), 9).await;
    let second = renew_agent_key(&dal, &first, rule).await.unwrap();
    let second = dal.api_keys().get_key(second.id).await.unwrap().unwrap();
    let third = renew_agent_key(&dal, &second, rule).await.unwrap();
    let (_, other) = agent_key(&state, &actuator_name(), 9).await;

    assert!(dal.api_keys().revoke_key(first.id).await.unwrap());
    let mut revoked = Vec::new();
    for id in [first.id, second.id, third.id, other.id] {
        revoked.push(dal.api_keys().get_key(id).await.unwrap().unwrap().revoked);
    }
    assert_eq!(revoked, [true, true, true, false]);
}

/// The actuator revokes the keys from before the oldest key that a pod
/// template names, and no newer one.
#[tokio::test]
#[serial]
async fn the_actuator_keeps_the_keys_since_the_oldest_one_in_use() {
    let state = test_state().await;
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let minter = DalKeyMinter::new(state.database.clone()).with_expiry(AgentKeyExpiry::default());
    let mut keys = Vec::new();
    for _ in 0..4 {
        keys.push(minter.mint("public").await.unwrap().id);
    }
    let keep = [keys[1].clone(), keys[3].clone()];
    minter.revoke_older("public", &keep).await.unwrap();
    let mut revoked = Vec::new();
    for id in &keys {
        let id = uuid::Uuid::parse_str(id).unwrap();
        revoked.push(dal.api_keys().get_key(id).await.unwrap().unwrap().revoked);
    }
    assert_eq!(revoked, [true, false, false, false]);
}
