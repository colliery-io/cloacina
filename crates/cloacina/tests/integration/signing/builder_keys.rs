/*
 *  Copyright 2027 Colliery Software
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

//! The builder keys of a tenant in the database (CLOACINA-T-1779), on each
//! backend.

use cloacina::dal::DAL;
use cloacina::database::UniversalUuid;
use cloacina::security::{BuilderKey, BuilderKeyError, BuilderKeyKind, BuilderKeyStore};

use crate::backend_test;

const KEK: [u8; 32] = [1; 32];

fn org() -> UniversalUuid {
    UniversalUuid::new_v4()
}

/// The kind of each key, and whether it is trusted, the oldest first.
async fn kinds(store: &BuilderKeyStore, org: UniversalUuid) -> Vec<(BuilderKeyKind, bool)> {
    let keys = store.list(org).await.unwrap();
    keys.iter()
        .map(|k| (k.kind, k.revoked_at.is_none()))
        .collect()
}

backend_test!(each_tenant_has_one_key_of_its_own, |guard: &mut _| {
    let store = store_of(guard);
    async move {
        let (a, b) = (org(), org());
        let key = store.ensure(a, &KEK).await.unwrap();
        let again = store.ensure(a, &KEK).await.unwrap();
        assert_eq!(again.public_key(), key.public_key());
        let other = store.ensure(b, &KEK).await.unwrap();
        assert_ne!(other.public_key(), key.public_key());
        assert_eq!(store.trusted(a).await.unwrap(), [key.public_key()]);
        assert_eq!(store.trusted(b).await.unwrap(), [other.public_key()]);
        assert_eq!(kinds(&store, a).await, [(BuilderKeyKind::Current, true)]);
    }
});

// A change keeps the trust in the old key until an operator revokes it. The
// current key cannot be revoked, and no tenant can revoke the key of another.
backend_test!(
    a_changed_key_stays_trusted_until_it_is_revoked,
    |guard: &mut _| {
        let store = store_of(guard);
        async move {
            let a = org();
            let old = store.ensure(a, &KEK).await.unwrap();
            let new = store.rotate(a, &KEK).await.unwrap();
            assert_ne!(new.public_key(), old.public_key());
            let now = store.ensure(a, &KEK).await.unwrap();
            assert_eq!(now.public_key(), new.public_key());
            assert_eq!(
                store.trusted(a).await.unwrap(),
                [old.public_key(), new.public_key()]
            );

            let keys = store.list(a).await.unwrap();
            assert_eq!(keys[0].kind, BuilderKeyKind::Former);
            let foreign = store.revoke(org(), keys[0].id).await.unwrap_err();
            assert!(matches!(foreign, BuilderKeyError::NotFound(_)), "{foreign}");
            let current = store.revoke(a, keys[1].id).await.unwrap_err();
            assert!(matches!(current, BuilderKeyError::Current(_)), "{current}");
            for _ in 0..2 {
                store.revoke(a, keys[0].id).await.unwrap();
            }
            assert_eq!(store.trusted(a).await.unwrap(), [new.public_key()]);
            assert_eq!(
                kinds(&store, a).await,
                [
                    (BuilderKeyKind::Former, false),
                    (BuilderKeyKind::Current, true)
                ]
            );
        }
    }
);

// An operator lost or changed the server key.
backend_test!(
    a_different_server_key_opens_no_key_and_a_start_replaces_it,
    |guard: &mut _| {
        let store = store_of(guard);
        async move {
            let (a, new_kek) = (org(), [2u8; 32]);
            let old = store.ensure(a, &KEK).await.unwrap();
            let error = store.ensure(a, &new_kek).await.unwrap_err();
            assert!(
                matches!(error, BuilderKeyError::Unreadable { .. }),
                "{error}"
            );
            let (same, replaced) = store.ensure_readable(a, &KEK).await.unwrap();
            assert_eq!((same.public_key(), replaced), (old.public_key(), None));

            let (new, replaced) = store.ensure_readable(a, &new_kek).await.unwrap();
            assert_eq!(replaced, Some(old.fingerprint()));
            assert_eq!(
                store.trusted(a).await.unwrap(),
                [old.public_key(), new.public_key()]
            );
            // `rotate` does not need the old server key either.
            store.rotate(a, &KEK).await.unwrap();
            assert_eq!(store.trusted(a).await.unwrap().len(), 3);

            let short = store.ensure(org(), &[1u8; 5]).await.unwrap_err();
            assert!(matches!(short, BuilderKeyError::Encryption(_)), "{short}");
        }
    }
);

backend_test!(
    a_compiler_writes_the_public_part_of_its_own_key_one_time,
    |guard: &mut _| {
        let store = store_of(guard);
        async move {
            let (a, key) = (org(), BuilderKey::generate());
            for _ in 0..2 {
                store.register_compiler_key(a, &key).await.unwrap();
            }
            assert_eq!(store.trusted(a).await.unwrap(), [key.public_key()]);
            assert_eq!(kinds(&store, a).await, [(BuilderKeyKind::Compiler, true)]);
            let id = store.list(a).await.unwrap()[0].id;
            store.revoke(a, id).await.unwrap();
            let revoked = store.register_compiler_key(a, &key).await.unwrap_err();
            assert!(matches!(revoked, BuilderKeyError::Revoked(_)), "{revoked}");
            assert!(store.trusted(a).await.unwrap().is_empty());
        }
    }
);

fn store_of(guard: &mut crate::fixtures::TestFixture) -> BuilderKeyStore {
    BuilderKeyStore::new(DAL::new(guard.get_database()))
}

/// Servers that start at the same time get one key for each tenant. Servers
/// that replace an unreadable key at the same time agree too.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn servers_that_start_together_make_one_key_for_each_tenant() {
    let fixture = crate::fixtures::get_or_init_postgres_fixture().await;
    // The guard stays until the end: the other tests reset the same schema.
    let mut guard = fixture.lock().unwrap_or_else(|e| e.into_inner());
    guard.reset_database().await;
    guard.initialize().await;
    let (url, schema) = (guard.get_database_url(), guard.get_schema());
    let servers: Vec<BuilderKeyStore> = (0..4)
        .map(|_| cloacina::Database::new_with_schema(&url, "cloacina", 2, Some(&schema)))
        .map(|db| BuilderKeyStore::new(DAL::new(db)))
        .collect();
    for round in 0..20 {
        let tenant = cloacina::security::tenant_org_id(&format!(
            "t1779_{round}_{}",
            uuid::Uuid::new_v4().simple()
        ));
        // The second start has a different server key.
        for (kek, trusted) in [(KEK, 1), ([2u8; 32], 2)] {
            let keys = futures::future::join_all(servers.iter().cloned().map(|store| {
                tokio::spawn(async move { store.ensure_readable(tenant, &kek).await })
            }))
            .await;
            let keys: Vec<[u8; 32]> = keys
                .into_iter()
                .map(|key| key.unwrap().unwrap().0.public_key())
                .collect();
            assert!(keys.iter().all(|key| *key == keys[0]), "{keys:?}");
            assert_eq!(servers[0].trusted(tenant).await.unwrap().len(), trusted);
        }
    }
}
