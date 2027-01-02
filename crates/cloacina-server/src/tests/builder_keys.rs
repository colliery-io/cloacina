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

//! The builder key of a tenant on a server (CLOACINA-T-1779): who makes it,
//! who gets it, how an operator changes it, and when it goes. The tests need
//! Postgres, like the other router tests.

use super::support::{admin_database, make_state_tenant, send};
use super::*;

use base64::Engine as _;
use cloacina::security::{BuilderKeyKind, BuilderKeyStore, KEK_ENV_VAR, tenant_org_id};

use crate::actuator::compiler::{AdminBuildCredentials, BuildCredentials};
use crate::builder_key_command::{BuilderKeyCommand, run};
use crate::builder_keys;

const KEK: [u8; 32] = [79; 32];

/// The server key in the environment, until the value goes.
struct Kek;

impl Kek {
    fn set() -> Self {
        // SAFETY: the tests that read the KEK are `#[serial]`.
        unsafe {
            std::env::set_var(
                KEK_ENV_VAR,
                base64::engine::general_purpose::STANDARD.encode(KEK),
            )
        };
        Self
    }
}

impl Drop for Kek {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe { std::env::remove_var(KEK_ENV_VAR) };
    }
}

fn store(state: &AppState) -> BuilderKeyStore {
    builder_keys::store(&state.database)
}

/// The create of a tenant makes its key. The builds of the tenant get that key
/// and no other. No answer holds the private part. The delete removes the key.
#[tokio::test]
#[serial]
async fn a_tenant_has_its_key_from_its_create_to_its_delete() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    let cleanup = Cleanup::new();
    let kek = Kek::set();
    let credentials = AdminBuildCredentials::new(state.database.clone());

    let mut keys = Vec::new();
    for label in ["a", "b"] {
        let name = format!("t1779_{label}_{}", uuid::Uuid::new_v4().simple());
        let tenant = cleanup.tenant(&name);
        let body = serde_json::json!({ "name": tenant });
        let (status, body) = send(&state, &token, "POST", "/v1/tenants", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let made = store(&state).list(tenant_org_id(&tenant)).await.unwrap();
        assert_eq!(made.len(), 1);
        assert_eq!(made[0].kind, BuilderKeyKind::Current);
        let given = credentials.builder_key(&tenant).await.unwrap().unwrap();
        assert_eq!(given.public_key().as_slice(), made[0].public_key);
        assert!(!body.to_string().contains(&given.to_secret_text()));
        keys.push((tenant, given));
    }
    assert_ne!(keys[0].1.public_key(), keys[1].1.public_key());

    for (tenant, key) in &keys {
        for uri in [
            "/v1/tenants".to_string(),
            format!("/v1/tenants/{tenant}/trusted-keys"),
            format!("/v1/tenants/{tenant}/audit"),
        ] {
            let (status, body) = send(&state, &token, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert!(!body.to_string().contains(&key.to_secret_text()), "{uri}");
        }
    }

    // A server with no key of its own gives none, and the builds still run.
    drop(kek);
    assert!(credentials.builder_key(&keys[0].0).await.unwrap().is_none());

    for (tenant, _) in &keys {
        let uri = format!("/v1/tenants/{tenant}");
        let (status, body) = send(&state, &token, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            store(&state)
                .list(tenant_org_id(tenant))
                .await
                .unwrap()
                .is_empty()
        );
    }
}

/// Two servers that start at the same time make one key for each tenant that
/// has none, also for `public`.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn two_servers_that_start_together_make_one_key_per_tenant() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let mut tenants = vec!["public".to_string()];
    for label in ["a", "b", "c"] {
        tenants.push(make_state_tenant(&cleanup, &state, "t1779", label).await);
    }
    let servers = [admin_database(), admin_database()];
    let (one, two) = tokio::join!(
        builder_keys::make_at_start(&servers[0], &KEK),
        builder_keys::make_at_start(&servers[1], &KEK)
    );
    one.expect("the first server");
    two.expect("the second server");
    for tenant in &tenants {
        let keys = store(&state).list(tenant_org_id(tenant)).await.unwrap();
        let current = keys
            .iter()
            .filter(|key| key.kind == BuilderKeyKind::Current)
            .count();
        assert_eq!(current, 1, "{tenant}");
        if tenant != "public" {
            assert_eq!(keys.len(), 1, "{tenant}");
        }
        store(&state)
            .ensure(tenant_org_id(tenant), &KEK)
            .await
            .unwrap();
    }
}

/// `cloacina-server builder-key`: a change reaches the next build, the old key
/// stays trusted until the operator revokes it, and no output holds a private
/// key.
#[tokio::test]
#[serial]
async fn an_operator_lists_changes_and_revokes_the_builder_keys() {
    let state = test_state().await;
    let cleanup = Cleanup::new();
    let tenant = make_state_tenant(&cleanup, &state, "t1779", "op").await;
    let org = tenant_org_id(&tenant);
    let call = async |command: BuilderKeyCommand| run(TEST_DB_URL, &command).await;
    let list = || BuilderKeyCommand::List {
        tenant: tenant.clone(),
    };
    let rotate = || BuilderKeyCommand::Rotate {
        tenant: tenant.clone(),
    };
    let revoke = |key_id| BuilderKeyCommand::Revoke {
        tenant: tenant.clone(),
        key_id,
    };

    assert_eq!(call(list()).await.unwrap(), "the tenant has no builder key");
    let no_kek = format!("{:#}", call(rotate()).await.unwrap_err());
    assert!(no_kek.contains(KEK_ENV_VAR), "{no_kek}");
    let _kek = Kek::set();
    let old = store(&state).ensure(org, &KEK).await.unwrap();
    let rotated = call(rotate()).await.unwrap();
    let credentials = AdminBuildCredentials::new(state.database.clone());
    let new = credentials.builder_key(&tenant).await.unwrap().unwrap();
    assert_eq!(rotated, format!("new builder key: {}", new.fingerprint()));
    assert_ne!(new.public_key(), old.public_key());

    let keys = store(&state).list(org).await.unwrap();
    let refused = call(revoke(keys[1].id.0)).await.unwrap_err().to_string();
    assert!(refused.contains("current builder key"), "{refused}");
    call(revoke(keys[0].id.0)).await.unwrap();
    assert_eq!(
        store(&state).trusted(org).await.unwrap(),
        [new.public_key()]
    );
    let listed = call(list()).await.unwrap();
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 2, "{listed}");
    assert!(lines[0].contains("former  revoked ") && lines[0].contains(&old.fingerprint()));
    assert!(lines[1].contains("current  trusted ") && lines[1].contains(&new.fingerprint()));
    let token = create_test_api_key(&state).await;
    let uri = format!("/v1/tenants/{tenant}/audit");
    let (_, audit) = send(&state, &token, "GET", &uri, None).await;
    let audit = audit.to_string();
    for action in ["builder_key.rotate", "builder_key.revoke"] {
        assert_eq!(audit.matches(action).count(), 1, "{audit}");
    }
    for key in [&old, &new] {
        assert!(!format!("{listed}{rotated}{audit}").contains(&key.to_secret_text()));
    }

    let unknown = BuilderKeyCommand::List {
        tenant: "t1779_nobody".to_string(),
    };
    let error = call(unknown).await.unwrap_err().to_string();
    assert!(error.contains("t1779_nobody"), "{error}");
    let public = BuilderKeyCommand::List {
        tenant: "public".to_string(),
    };
    call(public).await.expect("public is a tenant too");
}
