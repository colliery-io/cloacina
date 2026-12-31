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

//! The unit tests of `namespaces`.

use super::fake::*;
use super::*;

const NS: &str = "cloacina-tenant-public";

fn with_records(cluster: &Arc<FakeCluster>, records: FakeRecords) -> TenantNamespaces {
    TenantNamespaces::new(
        DEFAULT_NAMESPACE_PREFIX,
        "1-1",
        cluster.clone(),
        Arc::new(records),
    )
}

fn knows_key(key: &str) -> FakeRecords {
    FakeRecords {
        keys: [key.to_string()].into(),
        ..Default::default()
    }
}

/// The reason of a refused claim.
async fn refused(namespaces: &TenantNamespaces) -> String {
    match namespaces.claim("public").await {
        Err(ActuatorError::NamespaceTaken(reason)) => reason,
        other => panic!("not refused: {other:?}"),
    }
}

/// The first deployment makes the namespace. Its second replica uses it, and a
/// different deployment does not.
#[tokio::test]
async fn a_new_namespace_belongs_to_the_deployment_that_makes_it() {
    let cluster = Arc::new(FakeCluster::default());
    let first = namespaces_of(&cluster, "1-1");
    assert_eq!(first.claim("public").await.unwrap(), NS);
    assert_eq!(cluster.owner_of(NS).as_deref(), Some("1-1"));
    let replica = namespaces_of(&cluster, "1-1");
    assert_eq!(replica.claim("public").await.unwrap(), NS);
    assert_eq!(replica.refusal("public").await.unwrap(), None);

    let second = namespaces_of(&cluster, "2-2");
    let reason = refused(&second).await;
    assert!(reason.contains(NS), "{reason}");
    assert!(reason.contains("fleet.namespacePrefix"), "{reason}");
    assert_eq!(second.refusal("public").await.unwrap(), Some(reason));
    assert_eq!(second.for_removal("public", "x").await.unwrap(), None);
    assert_eq!(cluster.owner_of(NS).as_deref(), Some("1-1"));
}

/// The restored database has a new identity. The command of the reason gives
/// the namespace to the server, with no restart.
#[tokio::test]
async fn the_command_of_the_reason_gives_the_namespaces_back() {
    let cluster = Arc::new(FakeCluster::default());
    namespaces_of(&cluster, "1-1")
        .claim("public")
        .await
        .unwrap();
    let restored = namespaces_of(&cluster, "7-7");
    let reason = refused(&restored).await;
    assert!(
        reason.ends_with(
            "kubectl label namespace -l cloacina.deployment=1-1 cloacina.deployment=7-7 --overwrite"
        ),
        "{reason}"
    );
    cluster
        .namespaces
        .lock()
        .unwrap()
        .get_mut(NS)
        .unwrap()
        .deployment = Some("7-7".to_string());
    assert_eq!(restored.claim("public").await.unwrap(), NS);
}

/// An upgrade from 0.15.0: the agent Deployment names a key of this database,
/// so the namespace gets the label with no person.
#[tokio::test]
async fn an_upgrade_takes_the_namespace_whose_agent_key_it_knows() {
    let cluster = Arc::new(FakeCluster::with_unlabelled(NS, Some("k1"), vec![]));
    let own = with_records(&cluster, knows_key("k1"));
    assert_eq!(own.refusal("public").await.unwrap(), None);
    assert_eq!(cluster.owner_of(NS), None, "a read writes nothing");
    own.claim("public").await.unwrap();
    assert_eq!(cluster.owner_of(NS).as_deref(), Some("1-1"));
}

#[tokio::test]
async fn an_unlabelled_namespace_with_an_unknown_key_is_refused() {
    let cluster = Arc::new(FakeCluster::with_unlabelled(NS, Some("k2"), vec![]));
    let own = with_records(&cluster, knows_key("k1"));
    let reason = refused(&own).await;
    assert!(reason.contains("the key k2"), "{reason}");
    assert!(
        reason.ends_with(&format!(
            "kubectl label namespace {NS} cloacina.deployment=1-1"
        )),
        "{reason}"
    );
    assert_eq!(cluster.owner_of(NS), None);
}

/// A tenant with no agents: its builds show the owner. With no builds, nothing
/// shows a different deployment.
#[tokio::test]
async fn the_builds_show_the_owner_when_there_are_no_agents() {
    let (known, unknown) = (Uuid::new_v4(), Uuid::new_v4());
    let records = || FakeRecords {
        packages: [known].into(),
        ..Default::default()
    };
    for (builds, taken) in [
        (vec![], true),
        (vec![unknown, known], true),
        (vec![unknown], false),
    ] {
        let cluster = Arc::new(FakeCluster::with_unlabelled(NS, None, builds.clone()));
        let claim = with_records(&cluster, records()).claim("public").await;
        assert_eq!(claim.is_ok(), taken, "{builds:?}: {claim:?}");
    }
}

/// Two servers take one namespace at the same time: the write of the second one
/// fails, and it then sees the first one.
#[tokio::test]
async fn a_rival_that_writes_first_keeps_the_namespace() {
    for cluster in [
        FakeCluster::default(),
        FakeCluster::with_unlabelled(NS, None, vec![]),
    ] {
        *cluster.rival.lock().unwrap() = Some("2-2".to_string());
        let cluster = Arc::new(cluster);
        let reason = refused(&namespaces_of(&cluster, "1-1")).await;
        assert!(reason.contains("cloacina.deployment=2-2"), "{reason}");
        assert_eq!(cluster.owner_of(NS).as_deref(), Some("2-2"));
    }
}

/// With its own prefix, a deployment has its own namespaces. It does not take a
/// namespace that no cloacina server made.
#[tokio::test]
async fn a_prefix_gives_a_deployment_its_own_namespaces() {
    let cluster = Arc::new(FakeCluster::default());
    namespaces_of(&cluster, "1-1")
        .claim("public")
        .await
        .unwrap();
    let staging = TenantNamespaces::new(
        "staging-",
        "2-2",
        cluster.clone(),
        Arc::new(FakeRecords::default()),
    );
    assert_eq!(staging.claim("public").await.unwrap(), "staging-public");
    assert_eq!(cluster.names(), [NS, "staging-public"]);

    let foreign = FakeNamespace::default();
    let name = "staging-db".to_string();
    cluster.namespaces.lock().unwrap().insert(name, foreign);
    match staging.claim("db").await {
        Err(ActuatorError::NamespaceTaken(reason)) => {
            assert!(reason.contains("no cloacina server made it"), "{reason}");
        }
        other => panic!("not refused: {other:?}"),
    }
    assert_eq!(cluster.owner_of("staging-db"), None);
}

#[test]
fn the_prefix_must_start_the_name_of_a_namespace() {
    for unset in [None, Some(""), Some("  ")] {
        assert_eq!(
            namespace_prefix_from(unset).as_deref(),
            Ok(DEFAULT_NAMESPACE_PREFIX)
        );
    }
    assert_eq!(
        namespace_prefix_from(Some(" staging-")).as_deref(),
        Ok("staging-")
    );
    let long = format!("{}-", "a".repeat(PREFIX_MAX));
    for bad in ["staging", "Staging-", "-a-", "a_b-", "kube-", "-", &long] {
        let err = namespace_prefix_from(Some(bad)).unwrap_err();
        assert!(err.starts_with(NAMESPACE_PREFIX_ENV), "{err}");
    }
}

/// The longest prefix and the longest tenant name give a valid name.
#[test]
fn a_long_prefix_keeps_the_name_in_the_limit() {
    let prefix = format!("{}-", "a".repeat(PREFIX_MAX - 1));
    assert_eq!(namespace_in(&prefix, &"b".repeat(63)).len(), 63);
}

#[tokio::test]
async fn a_server_that_cannot_read_namespaces_does_not_start() {
    let cluster = Arc::new(FakeCluster {
        refuse_read: true,
        ..Default::default()
    });
    let err = namespaces_of(&cluster, "1-1").check_access().await;
    let err = err.unwrap_err().to_string();
    assert!(err.contains("may not get namespaces"), "{err}");
    namespaces().check_access().await.unwrap();
}
