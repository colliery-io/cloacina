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

//! The server replicas share the one-time key pool of an agent
//! (CLOACINA-T-1172). Two `AgentRegistry` values on one database stand for
//! two replicas behind a load balancer. These tests need Postgres, like the
//! other router tests of this crate.

use super::*;
use crate::agent_registry::AgentRegistry;
use crate::routes::agent::AGENT_KEY_POOL_TARGET;
use cloacina::dal::unified::FleetAgentRegistration;
use cloacina::security::ownership::Principal;
use cloacina_fleet_protocol::EphemeralKeyEntry;
use std::collections::HashSet;
use std::sync::Arc;

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn registration(agent_id: &str) -> FleetAgentRegistration {
    FleetAgentRegistration {
        agent_id: agent_id.to_string(),
        target_triple: "aarch64-apple-darwin".to_string(),
        capabilities: vec![],
        max_concurrency: 2,
        cpu_millis: None,
        memory_bytes: None,
        agent_version: None,
        protocol_version: None,
        plugin_interface_version: None,
    }
}

fn keys(n: usize) -> Vec<EphemeralKeyEntry> {
    (0..n)
        .map(|_| EphemeralKeyEntry {
            key_id: unique("k"),
            public_key_b64: "AAAA".to_string(),
        })
        .collect()
}

fn owner_of(tenant: &str) -> Principal {
    Principal {
        key_id: uuid::Uuid::new_v4(),
        tenant_id: Some(tenant.to_string()),
        is_admin: false,
    }
}

/// Two replicas on the database of `state`, and an agent that registered
/// through the first replica with `n` keys.
async fn two_replicas_and_an_agent(
    state: &AppState,
    n: usize,
) -> (Arc<AgentRegistry>, Arc<AgentRegistry>, String) {
    let replica_a = state.agent_registry.clone();
    let replica_b = Arc::new(AgentRegistry::new(
        state.database.clone(),
        std::time::Duration::from_secs(90),
    ));
    let agent = unique("pool-agent");
    replica_a
        .register(registration(&agent), keys(n), &owner_of(&unique("pool-t")))
        .await
        .expect("register")
        .expect("the key holds the id");
    (replica_a, replica_b, agent)
}

/// The agent registers through replica A. A dispatch from replica B takes a
/// key from the same pool. One replica takes each key, once. Before this fix,
/// each replica kept its own pool in memory, and replica B had none.
#[tokio::test]
#[serial]
async fn test_t1172_a_replica_that_did_not_get_the_keys_takes_one() {
    let state = test_state().await;
    let (replica_a, replica_b, agent) = two_replicas_and_an_agent(&state, 3).await;

    let from_b = replica_b.consume_secret_key(&agent).await.expect("read");
    assert!(
        from_b.is_some(),
        "replica B has no key for an agent that registered through replica A"
    );
    let from_a = replica_a.consume_secret_key(&agent).await.expect("read");
    let last = replica_b.consume_secret_key(&agent).await.expect("read");
    let taken: HashSet<String> = [from_b, from_a, last]
        .into_iter()
        .map(|k| k.expect("three keys").key_id)
        .collect();
    assert_eq!(taken.len(), 3, "each key is taken once");
    assert!(
        replica_a
            .consume_secret_key(&agent)
            .await
            .expect("read")
            .is_none()
    );

    // Both replicas ask the agent for the same top-up.
    assert_eq!(
        replica_a
            .key_pool_deficit(&agent, AGENT_KEY_POOL_TARGET)
            .await
            .unwrap(),
        AGENT_KEY_POOL_TARGET
    );
    assert_eq!(
        replica_b
            .key_pool_deficit(&agent, AGENT_KEY_POOL_TARGET)
            .await
            .unwrap(),
        AGENT_KEY_POOL_TARGET
    );

    // A top-up through B serves A.
    assert_eq!(
        replica_b
            .replenish_secret_keys(&agent, keys(2))
            .await
            .unwrap(),
        2
    );
    assert!(
        replica_a
            .consume_secret_key(&agent)
            .await
            .unwrap()
            .is_some()
    );

    // The keys go with the agent.
    replica_a.deregister(&agent).await.unwrap();
    assert_eq!(
        replica_b
            .key_pool_deficit(&agent, AGENT_KEY_POOL_TARGET)
            .await
            .unwrap(),
        AGENT_KEY_POOL_TARGET
    );
}

/// Many dispatches on two replicas take keys at the same moment. No replica
/// takes a key twice, and the replicas take as many keys as the pool held.
#[tokio::test]
#[serial]
async fn test_t1172_replicas_that_take_at_once_never_share_a_key() {
    let state = test_state().await;
    const POOL: usize = 16;
    let (replica_a, replica_b, agent) = two_replicas_and_an_agent(&state, POOL).await;

    let mut takes = Vec::new();
    for i in 0..(2 * POOL) {
        let replica = if i % 2 == 0 {
            replica_a.clone()
        } else {
            replica_b.clone()
        };
        let agent = agent.clone();
        takes.push(tokio::spawn(async move {
            replica.consume_secret_key(&agent).await
        }));
    }
    let mut taken = Vec::new();
    for take in takes {
        if let Some(key) = take.await.expect("join").expect("read") {
            taken.push(key.key_id);
        }
    }
    let distinct: HashSet<&String> = taken.iter().collect();
    assert_eq!(distinct.len(), taken.len(), "a key was taken twice");
    assert!(taken.len() <= POOL);
    // A take that lost each key it picked answers none; the rest are left.
    let mut left = 0;
    while replica_a
        .consume_secret_key(&agent)
        .await
        .unwrap()
        .is_some()
    {
        left += 1;
    }
    assert_eq!(taken.len() + left, POOL);

    replica_a.deregister(&agent).await.unwrap();
}

/// Each minute, one secret task per agent, from replica A and replica B in
/// turn. Replica A and replica B also answer the agent's heartbeat each 10 s,
/// in turn. The pool never becomes empty, and each dispatch gets a key of its
/// own.
#[tokio::test]
#[serial]
async fn test_t1172_the_pool_refills_before_it_is_empty() {
    let state = test_state().await;
    let (replica_a, replica_b, agent) =
        two_replicas_and_an_agent(&state, AGENT_KEY_POOL_TARGET).await;
    let replicas = [replica_a.clone(), replica_b.clone()];

    let mut used = HashSet::new();
    // 60 minutes, six heartbeats a minute.
    for minute in 0..60 {
        let dispatcher = &replicas[minute % 2];
        let key = dispatcher
            .consume_secret_key(&agent)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("the pool is empty at minute {minute}"));
        assert!(used.insert(key.key_id), "a key was used twice");
        for beat in 0..6 {
            let answering = &replicas[(minute + beat) % 2];
            let asked = answering
                .key_pool_deficit(&agent, AGENT_KEY_POOL_TARGET)
                .await
                .unwrap();
            if asked > 0 {
                // The agent posts what was asked; the top-up can land on
                // the other replica.
                replicas[(minute + beat + 1) % 2]
                    .replenish_secret_keys(&agent, keys(asked))
                    .await
                    .unwrap();
            }
        }
        assert_eq!(
            dispatcher
                .key_pool_deficit(&agent, AGENT_KEY_POOL_TARGET)
                .await
                .unwrap(),
            0,
            "the pool is full again after the heartbeats of minute {minute}"
        );
    }

    replica_a.deregister(&agent).await.unwrap();
}
