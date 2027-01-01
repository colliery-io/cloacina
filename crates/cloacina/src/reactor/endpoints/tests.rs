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

//! The unit tests of `endpoints`.

use super::*;
use std::sync::atomic::AtomicBool;

fn dummy_handle() -> ReactorHandle {
    ReactorHandle {
        cache: Arc::new(RwLock::new(
            crate::computation_graph::types::InputCache::new(),
        )),
        paused: Arc::new(AtomicBool::new(false)),
        stats: Arc::new(crate::reactor::runtime::ReactorStats::default()),
        barriers: Default::default(),
    }
}

/// An owner with no tenant: the embedded shape that most of these tests
/// use.
fn owner(reactor: &str) -> EndpointOwner {
    EndpointOwner::embedded(reactor)
}

/// An owner in one tenant and package.
fn tenant_owner(tenant: &str, package: &str, reactor: &str) -> EndpointOwner {
    EndpointOwner::new(Some(tenant.to_string()), Some(package.to_string()), reactor)
}

const GLOBAL: EndpointScope<'static> = EndpointScope {
    tenant_id: None,
    is_admin: false,
};

#[tokio::test]
async fn test_accumulator_descriptor_roundtrip_and_deregister() {
    // COLLIERY-I-0127 follow-up: the self-registered discoverability descriptor
    // is readable and cleared on deregister.
    let registry = EndpointRegistry::new();
    let acme = tenant_owner("acme", "mm-pkg", "market_maker");
    let acme_scope = EndpointScope::tenant("acme");
    assert!(
        registry
            .accumulator_descriptor("alpha", acme_scope)
            .await
            .is_none()
    );

    // The accumulator itself must exist for deregistration to own-match.
    let (tx, _rx) = mpsc::channel(10);
    registry
        .register_accumulator(&acme, "alpha".to_string(), tx)
        .await
        .unwrap();
    registry
        .register_accumulator_meta(
            &acme,
            "alpha".to_string(),
            AccumulatorDescriptor {
                reactor: "market_maker".to_string(),
                tenant_id: Some("acme".to_string()),
            },
        )
        .await;

    let d = registry
        .accumulator_descriptor("alpha", acme_scope)
        .await
        .expect("descriptor present");
    assert_eq!(d.reactor, "market_maker");
    assert_eq!(d.tenant_id.as_deref(), Some("acme"));

    registry.deregister_accumulator(&acme, "alpha").await;
    assert!(
        registry
            .accumulator_descriptor("alpha", acme_scope)
            .await
            .is_none(),
        "deregister should clear the descriptor"
    );
}

/// CLOACINA-T-1324: the send does not drop what a full channel cannot take.
/// It waits for room.
#[tokio::test]
async fn the_waiting_send_keeps_what_a_full_channel_cannot_take() {
    let registry = Arc::new(EndpointRegistry::new());
    let (tx, mut rx) = mpsc::channel(1);
    let o = owner("g");
    registry
        .register_accumulator(&o, "alpha".to_string(), tx)
        .await
        .unwrap();

    // The channel holds one: a send with a time limit gives nothing.
    registry
        .send_to_accumulator_waiting("alpha", GLOBAL, vec![0])
        .await
        .unwrap();
    let limited = registry.send_to_accumulator_waiting("alpha", GLOBAL, vec![9]);
    tokio::time::timeout(std::time::Duration::from_millis(50), limited)
        .await
        .expect_err("the channel is full");

    // The waiting sends arrive, each one, in their order.
    let sender = {
        let registry = registry.clone();
        tokio::spawn(async move {
            for n in 1..=3u8 {
                registry
                    .send_to_accumulator_waiting("alpha", GLOBAL, vec![n])
                    .await
                    .unwrap();
            }
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let mut received = Vec::new();
    for _ in 0..4 {
        received.push(rx.recv().await.unwrap());
    }
    sender.await.unwrap();
    assert_eq!(received, vec![vec![0], vec![1], vec![2], vec![3]]);

    // A closed channel is an error, not a wait.
    drop(rx);
    assert!(matches!(
        registry
            .send_to_accumulator_waiting("alpha", GLOBAL, vec![4])
            .await,
        Err(EndpointRegistryError::AccumulatorSendFailed { .. })
    ));
}

/// CLOACINA-T-1383: two channels have one name, and one is full. Before, the
/// event went to the other one only, and the send was a success. Now each
/// channel gets the event, or none does.
#[tokio::test]
async fn an_event_goes_to_each_channel_of_a_name_or_to_none() {
    let registry = EndpointRegistry::new();
    let (tx1, mut rx1) = mpsc::channel(10);
    let (tx2, mut rx2) = mpsc::channel(1);
    tx2.send(vec![0]).await.unwrap();
    let o = owner("g");
    for tx in [tx1, tx2] {
        registry
            .register_accumulator(&o, "alpha".to_string(), tx)
            .await
            .unwrap();
    }

    // With no wait, the caller hears that the event did not go.
    let refused =
        crate::reactor::routing::inject_event(&registry, None, "alpha", None, vec![1]).await;
    assert!(
        matches!(
            refused,
            Err(EndpointRegistryError::AccumulatorSendFailed { .. })
        ),
        "{refused:?}"
    );
    assert!(rx1.try_recv().is_err(), "no channel has the event");

    // A send that a time limit stops leaves nothing behind.
    let send = registry.send_to_accumulator_waiting("alpha", GLOBAL, vec![2]);
    tokio::time::timeout(std::time::Duration::from_millis(50), send)
        .await
        .expect_err("one channel is full");
    assert!(rx1.try_recv().is_err(), "no channel has the event");

    // With room, the two get it.
    let sent = tokio::join!(
        registry.send_to_accumulator_waiting("alpha", GLOBAL, vec![3]),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert_eq!(rx2.recv().await.unwrap(), vec![0]);
        }
    )
    .0;
    assert_eq!(sent.unwrap(), 2);
    assert_eq!(rx1.recv().await.unwrap(), vec![3]);
    assert_eq!(rx2.recv().await.unwrap(), vec![3]);

    // The registry forgets a closed channel.
    drop(rx2);
    let sent = registry
        .send_to_accumulator_waiting("alpha", GLOBAL, vec![4])
        .await;
    assert_eq!(sent.unwrap(), 1);
    assert_eq!(registry.accumulator_count("alpha", GLOBAL).await, 1);
}

#[tokio::test]
async fn test_register_send_deregister_accumulator() {
    let registry = EndpointRegistry::new();
    let (tx, mut rx) = mpsc::channel(10);
    let o = owner("g");

    registry
        .register_accumulator(&o, "alpha".to_string(), tx)
        .await
        .unwrap();

    let data = vec![1, 2, 3];
    let sent = registry
        .send_to_accumulator_waiting("alpha", GLOBAL, data.clone())
        .await
        .unwrap();
    assert_eq!(sent, 1);

    let received = rx.recv().await.unwrap();
    assert_eq!(received, data);

    registry.deregister_accumulator(&o, "alpha").await;

    let err = registry
        .send_to_accumulator_waiting("alpha", GLOBAL, vec![4, 5])
        .await
        .unwrap_err();
    assert!(matches!(err, EndpointRegistryError::AccumulatorNotFound(_)));
}

#[tokio::test]
async fn test_broadcast_to_multiple_accumulators() {
    let registry = EndpointRegistry::new();
    let (tx1, mut rx1) = mpsc::channel(10);
    let (tx2, mut rx2) = mpsc::channel(10);
    let o = owner("g");

    registry
        .register_accumulator(&o, "alpha".to_string(), tx1)
        .await
        .unwrap();
    registry
        .register_accumulator(&o, "alpha".to_string(), tx2)
        .await
        .unwrap();

    assert_eq!(registry.accumulator_count("alpha", GLOBAL).await, 2);

    let data = vec![10, 20, 30];
    let sent = registry
        .send_to_accumulator_waiting("alpha", GLOBAL, data.clone())
        .await
        .unwrap();
    assert_eq!(sent, 2);

    assert_eq!(rx1.recv().await.unwrap(), data);
    assert_eq!(rx2.recv().await.unwrap(), data);
}

#[tokio::test]
async fn test_send_to_unregistered_accumulator() {
    let registry = EndpointRegistry::new();
    let err = registry
        .send_to_accumulator_waiting("nonexistent", GLOBAL, vec![1])
        .await
        .unwrap_err();
    assert!(matches!(err, EndpointRegistryError::AccumulatorNotFound(_)));
}

#[tokio::test]
async fn test_register_send_deregister_reactor() {
    let registry = EndpointRegistry::new();
    let (tx, mut rx) = mpsc::channel(10);
    let o = owner("market_maker");

    registry
        .register_reactor(&o, "market_maker".to_string(), tx, dummy_handle())
        .await
        .unwrap();

    registry
        .send_to_reactor("market_maker", GLOBAL, ManualCommand::ForceFire)
        .await
        .unwrap();

    let cmd = rx.recv().await.unwrap();
    assert!(matches!(cmd, ManualCommand::ForceFire));

    registry.deregister_reactor(&o, "market_maker").await;

    let err = registry
        .send_to_reactor("market_maker", GLOBAL, ManualCommand::ForceFire)
        .await
        .unwrap_err();
    assert!(matches!(err, EndpointRegistryError::ReactorNotFound(_)));
}

#[tokio::test]
async fn test_send_to_unregistered_reactor() {
    let registry = EndpointRegistry::new();
    let err = registry
        .send_to_reactor("nonexistent", GLOBAL, ManualCommand::ForceFire)
        .await
        .unwrap_err();
    assert!(matches!(err, EndpointRegistryError::ReactorNotFound(_)));
}

#[tokio::test]
async fn test_closed_accumulator_channel_pruned() {
    let registry = EndpointRegistry::new();
    let (tx1, rx1) = mpsc::channel(10);
    let (tx2, mut rx2) = mpsc::channel(10);
    let o = owner("g");

    registry
        .register_accumulator(&o, "alpha".to_string(), tx1)
        .await
        .unwrap();
    registry
        .register_accumulator(&o, "alpha".to_string(), tx2)
        .await
        .unwrap();

    // Drop rx1 — its channel is now closed
    drop(rx1);

    let data = vec![42];
    let sent = registry
        .send_to_accumulator_waiting("alpha", GLOBAL, data.clone())
        .await
        .unwrap();
    assert_eq!(sent, 1); // only tx2 succeeded

    assert_eq!(rx2.recv().await.unwrap(), data);

    // Closed channel should have been pruned
    assert_eq!(registry.accumulator_count("alpha", GLOBAL).await, 1);
}

#[tokio::test]
async fn test_list_accumulators_and_reactors() {
    let registry = EndpointRegistry::new();
    let (tx1, _rx1) = mpsc::channel(10);
    let (tx2, _rx2) = mpsc::channel::<ManualCommand>(10);

    registry
        .register_accumulator(&owner("g"), "alpha".to_string(), tx1)
        .await
        .unwrap();
    registry
        .register_reactor(
            &owner("market_maker"),
            "market_maker".to_string(),
            tx2,
            dummy_handle(),
        )
        .await
        .unwrap();

    let accumulators = registry.list_accumulators().await;
    assert_eq!(accumulators, vec!["alpha"]);

    let reactors = registry.list_reactors().await;
    assert_eq!(reactors, vec!["market_maker"]);
}

#[tokio::test]
async fn test_accumulator_auth_deny_by_default() {
    let registry = EndpointRegistry::new();
    let key_id = uuid::Uuid::new_v4();
    let ctx = KeyContext {
        key_id: &key_id,
        tenant_id: None,
        is_admin: false,
    };
    // No policy set → deny
    let err = registry
        .check_accumulator_auth("alpha", &ctx)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EndpointRegistryError::AccumulatorUnauthorized(_)
    ));
}

#[tokio::test]
async fn test_accumulator_auth_authorized_key() {
    let registry = EndpointRegistry::new();
    let key_id = uuid::Uuid::new_v4();

    registry
        .set_accumulator_policy(
            &owner("g"),
            "alpha".to_string(),
            AccumulatorAuthPolicy {
                allow_all_authenticated: false,
                allowed_tenants: Vec::new(),
                allowed_producers: vec![key_id],
            },
        )
        .await;

    // Authorized key succeeds
    let ctx = KeyContext {
        key_id: &key_id,
        tenant_id: None,
        is_admin: false,
    };
    registry
        .check_accumulator_auth("alpha", &ctx)
        .await
        .unwrap();

    // Different key is denied
    let other_key = uuid::Uuid::new_v4();
    let other_ctx = KeyContext {
        key_id: &other_key,
        tenant_id: None,
        is_admin: false,
    };
    let err = registry
        .check_accumulator_auth("alpha", &other_ctx)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EndpointRegistryError::AccumulatorUnauthorized(_)
    ));
}

#[tokio::test]
async fn test_accumulator_auth_tenant_scoped() {
    let registry = EndpointRegistry::new();
    let key_id = uuid::Uuid::new_v4();

    registry
        .set_accumulator_policy(
            &owner("g"),
            "alpha".to_string(),
            AccumulatorAuthPolicy::for_tenant("acme"),
        )
        .await;

    // Acme key → allowed
    let acme_ctx = KeyContext {
        key_id: &key_id,
        tenant_id: Some("acme"),
        is_admin: false,
    };
    registry
        .check_accumulator_auth("alpha", &acme_ctx)
        .await
        .unwrap();

    // Other tenant → denied
    let other_ctx = KeyContext {
        key_id: &key_id,
        tenant_id: Some("other"),
        is_admin: false,
    };
    assert!(
        registry
            .check_accumulator_auth("alpha", &other_ctx)
            .await
            .is_err()
    );

    // Admin → always allowed
    let admin_ctx = KeyContext {
        key_id: &key_id,
        tenant_id: Some("other"),
        is_admin: true,
    };
    registry
        .check_accumulator_auth("alpha", &admin_ctx)
        .await
        .unwrap();

    // Global key (no tenant) → denied for tenant-scoped endpoint
    let global_ctx = KeyContext {
        key_id: &key_id,
        tenant_id: None,
        is_admin: false,
    };
    assert!(
        registry
            .check_accumulator_auth("alpha", &global_ctx)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn test_reactor_auth_with_operation_permissions() {
    let registry = EndpointRegistry::new();
    let key_id = uuid::Uuid::new_v4();

    let mut op_perms = HashMap::new();
    op_perms.insert(key_id, vec![ReactorOp::ForceFire, ReactorOp::GetState]);

    registry
        .set_reactor_policy(
            &owner("mm"),
            "mm".to_string(),
            ReactorAuthPolicy {
                allow_all_authenticated: false,
                allowed_tenants: Vec::new(),
                allowed_operators: vec![key_id],
                operation_permissions: op_perms,
            },
        )
        .await;

    let ctx = KeyContext {
        key_id: &key_id,
        tenant_id: None,
        is_admin: false,
    };

    // Authorized ops succeed
    registry
        .check_reactor_op_auth("mm", &ctx, &ReactorOp::ForceFire)
        .await
        .unwrap();
    registry
        .check_reactor_op_auth("mm", &ctx, &ReactorOp::GetState)
        .await
        .unwrap();

    // Unauthorized op denied
    let err = registry
        .check_reactor_op_auth("mm", &ctx, &ReactorOp::Pause)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EndpointRegistryError::OperationNotPermitted { .. }
    ));
}

// -----------------------------------------------------------------
// CLOACINA-T-0921: tenant is THE isolation boundary
// -----------------------------------------------------------------

/// Two tenants each add an accumulator named `ticks`. An inject into the
/// one of tenant A must NOT reach tenant B. The unload of A must leave B
/// alive.
#[tokio::test]
async fn test_cloaci_t_0921_same_name_accumulators_isolated_across_tenants() {
    let registry = EndpointRegistry::new();
    let acme = tenant_owner("acme", "acme-feed", "market_maker");
    let globex = tenant_owner("globex", "globex-feed", "risk_engine");

    let (tx_a, mut rx_a) = mpsc::channel(10);
    let (tx_b, mut rx_b) = mpsc::channel(10);
    registry
        .register_accumulator(&acme, "ticks".to_string(), tx_a)
        .await
        .expect("tenant A registers");
    registry
        .register_accumulator(&globex, "ticks".to_string(), tx_b)
        .await
        .expect("tenant B registers the same name in its own tenant");

    // Inject as tenant A.
    let payload = vec![7, 7, 7];
    let sent = registry
        .send_to_accumulator_waiting("ticks", EndpointScope::tenant("acme"), payload.clone())
        .await
        .expect("A's inject lands");
    assert_eq!(sent, 1, "exactly one recipient — A's own accumulator");
    assert_eq!(rx_a.try_recv().unwrap(), payload);
    assert!(
        rx_b.try_recv().is_err(),
        "tenant B must receive nothing from tenant A's inject"
    );

    // Unloading A leaves B intact and reachable.
    registry.deregister_accumulator(&acme, "ticks").await;
    assert!(
        registry
            .send_to_accumulator_waiting("ticks", EndpointScope::tenant("acme"), vec![1])
            .await
            .is_err(),
        "A's accumulator is gone"
    );
    let sent_b = registry
        .send_to_accumulator_waiting("ticks", EndpointScope::tenant("globex"), vec![9])
        .await
        .expect("B survives A's unload");
    assert_eq!(sent_b, 1);
    assert_eq!(rx_b.try_recv().unwrap(), vec![9]);
}

/// A tenant cannot reach the endpoint of another tenant by its name. A
/// caller with no tenant that is not an admin cannot either.
#[tokio::test]
async fn test_cloaci_t_0921_cross_tenant_lookup_is_not_found() {
    let registry = EndpointRegistry::new();
    let acme = tenant_owner("acme", "acme-feed", "market_maker");
    let (tx, _rx) = mpsc::channel(10);
    registry
        .register_accumulator(&acme, "ticks".to_string(), tx)
        .await
        .unwrap();

    for scope in [EndpointScope::tenant("globex"), EndpointScope::untenanted()] {
        let err = registry
            .send_to_accumulator_waiting("ticks", scope, vec![1])
            .await
            .unwrap_err();
        assert!(
            matches!(err, EndpointRegistryError::AccumulatorNotFound(_)),
            "cross-tenant/global lookup must not resolve, got {err:?}"
        );
    }

    // An admin reaches it, because the name is unambiguous.
    registry
        .send_to_accumulator_waiting("ticks", EndpointScope::admin(), vec![1])
        .await
        .expect("admin resolves the unique cross-tenant match");
}

/// An admin that names an endpoint in two tenants gets a refusal, not a
/// random choice.
#[tokio::test]
async fn test_cloaci_t_0921_admin_ambiguous_name_refused() {
    let registry = EndpointRegistry::new();
    let (tx_a, _ra) = mpsc::channel(10);
    let (tx_b, _rb) = mpsc::channel(10);
    registry
        .register_accumulator(&tenant_owner("acme", "p", "r"), "ticks".to_string(), tx_a)
        .await
        .unwrap();
    registry
        .register_accumulator(&tenant_owner("globex", "p", "r"), "ticks".to_string(), tx_b)
        .await
        .unwrap();

    let err = registry
        .send_to_accumulator_waiting("ticks", EndpointScope::admin(), vec![1])
        .await
        .unwrap_err();
    match err {
        EndpointRegistryError::AmbiguousEndpoint {
            name, mut tenants, ..
        } => {
            assert_eq!(name, "ticks");
            tenants.sort();
            assert_eq!(tenants, vec!["acme".to_string(), "globex".to_string()]);
        }
        other => panic!("expected AmbiguousEndpoint, got {other:?}"),
    }
}

/// When two packages in the SAME tenant claim one accumulator name, the
/// load fails with an error. No accumulator gets the messages of the
/// other.
#[tokio::test]
async fn test_cloaci_t_0921_same_tenant_second_claim_rejects_loudly() {
    let registry = EndpointRegistry::new();
    let first = tenant_owner("acme", "pkg-one", "reactor_one");
    let second = tenant_owner("acme", "pkg-two", "reactor_two");

    let (tx1, mut rx1) = mpsc::channel(10);
    let (tx2, mut rx2) = mpsc::channel(10);
    registry
        .register_accumulator(&first, "ticks".to_string(), tx1)
        .await
        .expect("first claim wins");

    let err = registry
        .register_accumulator(&second, "ticks".to_string(), tx2)
        .await
        .expect_err("second package must be rejected");
    let msg = err.to_string();
    assert!(matches!(
        err,
        EndpointRegistryError::EndpointOwnershipConflict { .. }
    ));
    assert!(
        msg.contains("pkg-one") && msg.contains("pkg-two") && msg.contains("acme"),
        "error must name both packages and the tenant: {msg}"
    );

    // The incumbent is untouched: it still receives, the rejected one never does.
    registry
        .send_to_accumulator_waiting("ticks", EndpointScope::tenant("acme"), vec![5])
        .await
        .unwrap();
    assert_eq!(rx1.try_recv().unwrap(), vec![5]);
    assert!(rx2.try_recv().is_err());
}

/// The same rule for reactors.
#[tokio::test]
async fn test_cloaci_t_0921_reactor_same_tenant_second_claim_rejects() {
    let registry = EndpointRegistry::new();
    let first = tenant_owner("acme", "pkg-one", "rx");
    let second = tenant_owner("acme", "pkg-two", "rx");
    let (tx1, _r1) = mpsc::channel(10);
    let (tx2, _r2) = mpsc::channel(10);

    registry
        .register_reactor(&first, "rx".to_string(), tx1, dummy_handle())
        .await
        .unwrap();
    let err = registry
        .register_reactor(&second, "rx".to_string(), tx2, dummy_handle())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EndpointRegistryError::EndpointOwnershipConflict { .. }
    ));
}

/// A deregistration acts for its owner only. The unload of another
/// package does nothing.
#[tokio::test]
async fn test_cloaci_t_0921_deregister_is_owner_scoped() {
    let registry = EndpointRegistry::new();
    let mine = tenant_owner("acme", "pkg-one", "rx-one");
    let theirs = tenant_owner("acme", "pkg-two", "rx-two");
    let (tx, _rx) = mpsc::channel(10);
    registry
        .register_accumulator(&mine, "ticks".to_string(), tx)
        .await
        .unwrap();

    // A different package in the same tenant cannot tear it down.
    registry.deregister_accumulator(&theirs, "ticks").await;
    assert_eq!(
        registry
            .accumulator_count("ticks", EndpointScope::tenant("acme"))
            .await,
        1,
        "another package's deregister must be a no-op"
    );

    registry.deregister_accumulator(&mine, "ticks").await;
    assert_eq!(
        registry
            .accumulator_count("ticks", EndpointScope::tenant("acme"))
            .await,
        0
    );
}

/// The health list filters on the tenant of the key, not only on the
/// policy.
#[tokio::test]
async fn test_cloaci_t_0921_health_listing_filters_by_key_tenant() {
    let registry = EndpointRegistry::new();
    let (tx_a, _ra) = mpsc::channel(10);
    let (tx_b, _rb) = mpsc::channel(10);
    registry
        .register_accumulator(&tenant_owner("acme", "p", "r"), "a_acc".to_string(), tx_a)
        .await
        .unwrap();
    registry
        .register_accumulator(&tenant_owner("globex", "p", "r"), "b_acc".to_string(), tx_b)
        .await
        .unwrap();
    // Deliberately leave both policies unset — the pre-T-0921 code would
    // then fall back to allow_all and expose BOTH names to either tenant.

    let key_id = uuid::Uuid::new_v4();
    let acme_ctx = KeyContext {
        key_id: &key_id,
        tenant_id: Some("acme"),
        is_admin: false,
    };
    let visible: Vec<String> = registry
        .list_accumulators_with_health_for_key(&acme_ctx)
        .await
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    assert_eq!(visible, vec!["a_acc".to_string()]);
}

// CLOACINA-T-1053: "no tenant" grants nothing by itself

fn ctx<'a>(key_id: &'a uuid::Uuid, tenant: Option<&'a str>, is_admin: bool) -> KeyContext<'a> {
    KeyContext {
        key_id,
        tenant_id: tenant,
        is_admin,
    }
}

/// A registry that requires tenants. It holds the accumulator `ticks` and
/// the reactor `rx` of `public` and of `acme`, each with its tenant
/// policy.
async fn server_registry() -> (EndpointRegistry, Vec<mpsc::Receiver<Vec<u8>>>) {
    let registry = EndpointRegistry::requiring_tenants();
    let mut receivers = Vec::new();
    for tenant in ["public", "acme"] {
        let owner = tenant_owner(tenant, "pkg", "rx");
        let (tx, rx) = mpsc::channel(10);
        receivers.push(rx);
        registry
            .register_accumulator(&owner, "ticks".to_string(), tx)
            .await
            .unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::channel(10);
        registry
            .register_reactor(&owner, "rx".to_string(), cmd_tx, dummy_handle())
            .await
            .unwrap();
        registry
            .set_accumulator_policy(
                &owner,
                "ticks".to_string(),
                AccumulatorAuthPolicy::for_tenant(tenant),
            )
            .await;
        registry
            .set_reactor_policy(
                &owner,
                "rx".to_string(),
                ReactorAuthPolicy::for_tenant(tenant),
            )
            .await;
    }
    (registry, receivers)
}

#[test]
fn test_t1053_may_act_for_needs_admin_or_the_same_tenant() {
    let id = uuid::Uuid::new_v4();
    // An admin acts for every owner, with or without a tenant of its own.
    assert!(ctx(&id, None, true).may_act_for(Some("acme")));
    assert!(ctx(&id, None, true).may_act_for(None));
    // A tenant key acts for its own tenant only.
    assert!(ctx(&id, Some("acme"), false).may_act_for(Some("acme")));
    assert!(!ctx(&id, Some("acme"), false).may_act_for(Some("globex")));
    assert!(!ctx(&id, Some("acme"), false).may_act_for(None));
    // A key with no tenant that is not an admin acts for nobody, not even
    // for an owner with no tenant.
    assert!(!ctx(&id, None, false).may_act_for(Some("acme")));
    assert!(!ctx(&id, None, false).may_act_for(Some("public")));
    assert!(!ctx(&id, None, false).may_act_for(None));
}

#[tokio::test]
async fn test_t1053_server_registry_refuses_an_endpoint_with_no_tenant() {
    let registry = EndpointRegistry::requiring_tenants();
    assert!(registry.tenants_required());
    let (tx, _rx) = mpsc::channel(10);
    let err = registry
        .register_accumulator(&owner("rx"), "ticks".to_string(), tx)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EndpointRegistryError::TenantRequired {
            kind: "accumulator",
            ..
        }
    ));
    let (cmd_tx, _cmd_rx) = mpsc::channel(10);
    let err = registry
        .register_reactor(&owner("rx"), "rx".to_string(), cmd_tx, dummy_handle())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EndpointRegistryError::TenantRequired {
            kind: "reactor",
            ..
        }
    ));
    assert!(registry.list_accumulator_keys().await.is_empty());
    assert!(registry.list_reactor_keys().await.is_empty());
}

/// The key an OIDC `_` rule makes: no tenant, not an admin.
#[tokio::test]
async fn test_t1053_no_tenant_non_admin_key_reaches_nothing_on_a_server() {
    let (registry, mut receivers) = server_registry().await;
    let id = uuid::Uuid::new_v4();
    let nobody = ctx(&id, None, false);

    assert!(
        registry
            .check_accumulator_auth("ticks", &nobody)
            .await
            .is_err()
    );
    assert!(registry.check_reactor_auth("rx", &nobody).await.is_err());
    for op in [
        ReactorOp::ForceFire,
        ReactorOp::FireWith,
        ReactorOp::Pause,
        ReactorOp::Resume,
        ReactorOp::GetState,
    ] {
        assert!(
            registry
                .check_reactor_op_auth("rx", &nobody, &op)
                .await
                .is_err(),
            "{op:?} must be denied"
        );
    }
    assert!(
        registry
            .list_accumulators_with_health_for_key(&nobody)
            .await
            .is_empty()
    );

    let scope = EndpointScope::from_key_context(&nobody);
    assert!(matches!(
        registry
            .send_to_accumulator_waiting("ticks", scope, vec![1])
            .await,
        Err(EndpointRegistryError::AccumulatorNotFound(_))
    ));
    assert!(matches!(
        registry
            .send_to_reactor("rx", scope, ManualCommand::ForceFire)
            .await,
        Err(EndpointRegistryError::ReactorNotFound(_))
    ));
    assert!(registry.get_reactor_handle("rx", scope).await.is_none());
    for rx in receivers.iter_mut() {
        assert!(rx.try_recv().is_err(), "no tenant may receive the event");
    }
}

/// `public` is a tenant like any other. The key of another tenant cannot
/// see, inject into, fire or pause its graphs.
#[tokio::test]
async fn test_t1053_public_endpoints_are_closed_to_other_tenants() {
    let registry = EndpointRegistry::requiring_tenants();
    let public = tenant_owner("public", "pkg", "pub_rx");
    let (tx, mut rx) = mpsc::channel(10);
    registry
        .register_accumulator(&public, "pub_ticks".to_string(), tx)
        .await
        .unwrap();
    let (cmd_tx, mut cmd_rx) = mpsc::channel(10);
    registry
        .register_reactor(&public, "pub_rx".to_string(), cmd_tx, dummy_handle())
        .await
        .unwrap();
    registry
        .set_accumulator_policy(
            &public,
            "pub_ticks".to_string(),
            AccumulatorAuthPolicy::for_tenant("public"),
        )
        .await;
    registry
        .set_reactor_policy(
            &public,
            "pub_rx".to_string(),
            ReactorAuthPolicy::for_tenant("public"),
        )
        .await;

    let id = uuid::Uuid::new_v4();
    let acme = ctx(&id, Some("acme"), false);
    let acme_scope = EndpointScope::from_key_context(&acme);
    assert!(
        registry
            .check_accumulator_auth("pub_ticks", &acme)
            .await
            .is_err()
    );
    assert!(registry.check_reactor_auth("pub_rx", &acme).await.is_err());
    assert!(
        registry
            .check_reactor_op_auth("pub_rx", &acme, &ReactorOp::Pause)
            .await
            .is_err()
    );
    assert!(
        registry
            .check_reactor_op_auth("pub_rx", &acme, &ReactorOp::ForceFire)
            .await
            .is_err()
    );
    assert!(
        registry
            .list_accumulators_with_health_for_key(&acme)
            .await
            .is_empty()
    );
    assert!(
        registry
            .send_to_accumulator_waiting("pub_ticks", acme_scope, vec![1])
            .await
            .is_err()
    );
    assert!(
        registry
            .send_to_reactor("pub_rx", acme_scope, ManualCommand::ForceFire)
            .await
            .is_err()
    );
    assert!(
        registry
            .get_reactor_handle("pub_rx", acme_scope)
            .await
            .is_none()
    );
    assert!(rx.try_recv().is_err());
    assert!(cmd_rx.try_recv().is_err());

    // A `public` key and an admin reach them.
    let public_key = ctx(&id, Some("public"), false);
    assert!(
        registry
            .check_accumulator_auth("pub_ticks", &public_key)
            .await
            .is_ok()
    );
    assert!(
        registry
            .check_reactor_op_auth("pub_rx", &public_key, &ReactorOp::ForceFire)
            .await
            .is_ok()
    );
    let listed: Vec<String> = registry
        .list_accumulators_with_health_for_key(&public_key)
        .await
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    assert_eq!(listed, vec!["pub_ticks".to_string()]);
    let admin = ctx(&id, None, true);
    assert!(
        registry
            .check_accumulator_auth("pub_ticks", &admin)
            .await
            .is_ok()
    );
    assert!(registry.check_reactor_auth("pub_rx", &admin).await.is_ok());
}

/// Embedded use (no server, no tenants) keeps the open behaviour. Any key
/// can reach an endpoint with no tenant and the allow-all policy.
#[tokio::test]
async fn test_t1053_embedded_registry_keeps_allow_all_for_untenanted() {
    let registry = EndpointRegistry::new();
    assert!(!registry.tenants_required());
    let embedded = owner("rx");
    let (tx, mut rx) = mpsc::channel(10);
    registry
        .register_accumulator(&embedded, "ticks".to_string(), tx)
        .await
        .unwrap();
    registry
        .set_accumulator_policy(
            &embedded,
            "ticks".to_string(),
            AccumulatorAuthPolicy::allow_all(),
        )
        .await;

    let id = uuid::Uuid::new_v4();
    for key in [ctx(&id, None, false), ctx(&id, Some("acme"), false)] {
        assert!(registry.check_accumulator_auth("ticks", &key).await.is_ok());
        assert_eq!(
            registry
                .list_accumulators_with_health_for_key(&key)
                .await
                .len(),
            1
        );
    }
    registry
        .send_to_accumulator_waiting("ticks", EndpointScope::tenant("acme"), vec![7])
        .await
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), vec![7]);
}
