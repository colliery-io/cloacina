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

//! Router tests of the pool Secret fields (CLOACINA-T-1510). `PUT
//! .../pools/{pool}` takes `tenant_env`, `secret_env` and `secret_files`, and
//! `GET` gives them back. A body of 0.13 with none of them works as before.
//! A bad name, a reserved Secret and a path outside the root get a 400.

use super::*;
use cloacina_service_dal::ServiceDal;

const POOL_URI: &str = "/v1/tenants/public/pools/t1510-secrets";

async fn send(
    state: &AppState,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    let body = match body {
        Some(b) => {
            req = req.header("Content-Type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    send_request(build_router(state.clone()), req.body(body).unwrap()).await
}

/// Removes the test pool when the test ends, also on a failure.
async fn remove_pool(state: &AppState) {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let _ = dal.agent_pools().delete("public", "t1510-secrets").await;
}

#[tokio::test]
#[serial]
async fn pool_secret_fields_round_trip_through_the_api() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    remove_pool(&state).await;

    let body = serde_json::json!({
        "max_agents": 0,
        "tenant_env": false,
        "secret_env": ["etl-warehouse", "etl-shared"],
        "secret_files": [
            { "secret": "etl-tls" },
            { "secret": "etl-ssh", "mount_path": "/var/run/cloacina/secrets/ssh" },
        ],
    });
    let (status, put) = send(&state, "PUT", POOL_URI, &token, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{put}");
    assert_eq!(put["settings"], body, "{put}");

    let (status, got) = send(&state, "GET", POOL_URI, &token, None).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["settings"], body, "{got}");
    // The stored row holds the names, in the given order.
    let stored = cloacina::dal::DAL::new(state.database.clone())
        .agent_pools()
        .get("public", "t1510-secrets")
        .await
        .unwrap()
        .expect("a stored row");
    let stored: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored, body);

    remove_pool(&state).await;
}

#[tokio::test]
#[serial]
async fn a_pool_body_of_0_13_works_as_before() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    remove_pool(&state).await;

    let body = serde_json::json!({
        "max_agents": 0,
        "memory_limit": "2Gi",
        "pod_labels": { "team": "data" },
    });
    let (status, put) = send(&state, "PUT", POOL_URI, &token, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{put}");
    // No new field appears in the answer or in the row.
    assert_eq!(put["settings"], body, "{put}");
    let stored = cloacina::dal::DAL::new(state.database.clone())
        .agent_pools()
        .get("public", "t1510-secrets")
        .await
        .unwrap()
        .expect("a stored row");
    assert_eq!(
        stored,
        r#"{"memory_limit":"2Gi","pod_labels":{"team":"data"},"max_agents":0}"#
    );

    remove_pool(&state).await;
}

#[tokio::test]
#[serial]
async fn bad_pool_secrets_are_a_400() {
    let state = test_state().await;
    let token = create_test_api_key(&state).await;
    remove_pool(&state).await;

    for (body, says) in [
        (
            serde_json::json!({ "max_agents": 0, "secret_env": ["Bad_Name"] }),
            "secret_env[0]",
        ),
        (
            serde_json::json!({ "max_agents": 0, "secret_env": ["cloacina-agent-key"] }),
            "reserved",
        ),
        (
            serde_json::json!({
                "max_agents": 0,
                "secret_files": [{ "secret": "cloacina-compiler-db" }],
            }),
            "reserved",
        ),
        (
            serde_json::json!({
                "max_agents": 0,
                "secret_files": [{ "secret": "etl-tls", "mount_path": "/etc/ssl" }],
            }),
            "/var/run/cloacina/secrets",
        ),
        (
            serde_json::json!({ "max_agents": 0, "secret_env": ["a", "a"] }),
            "twice",
        ),
    ] {
        let (status, answer) = send(&state, "PUT", POOL_URI, &token, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(answer["code"], "invalid_pool_settings", "{body}: {answer}");
        assert!(
            answer["error"].as_str().unwrap_or("").contains(says),
            "{body}: {answer}"
        );
    }
    // A misspelt field of an entry is refused, not dropped.
    let (status, answer) = send(
        &state,
        "PUT",
        POOL_URI,
        &token,
        Some(serde_json::json!({
            "max_agents": 0,
            "secret_files": [{ "secret": "etl-tls", "mountpath": "/var/run/cloacina/secrets/x" }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    // Nothing was stored.
    assert!(
        cloacina::dal::DAL::new(state.database.clone())
            .agent_pools()
            .get("public", "t1510-secrets")
            .await
            .unwrap()
            .is_none()
    );
}

/// An actuator that reports one missing Secret for the test pool
/// (CLOACINA-T-1511).
struct MissingSecretActuator;

#[async_trait::async_trait]
impl crate::actuator::FleetActuator for MissingSecretActuator {
    async fn reconcile(
        &self,
        _tenant_id: &str,
        desired: u32,
    ) -> Result<crate::actuator::ReconcileOutcome, crate::actuator::ActuatorError> {
        Ok(crate::actuator::ReconcileOutcome {
            running: desired,
            ..Default::default()
        })
    }

    async fn pool_problems(
        &self,
        tenant_id: &str,
        pool: &str,
    ) -> Result<Vec<String>, crate::actuator::ActuatorError> {
        Ok(if pool == "t1510-secrets" {
            vec![format!(
                "secret 'etl-tls' not found in namespace cloacina-tenant-{tenant_id}"
            )]
        } else {
            Vec::new()
        })
    }

    fn kind(&self) -> &'static str {
        "test"
    }
}

/// CLOACINA-T-1511: `GET` of a pool and of the list carry the problems the
/// actuator reads. A pool with none has an empty list.
#[tokio::test]
#[serial]
async fn the_pool_routes_carry_the_actuator_problems() {
    let mut state = test_state().await;
    state.fleet_actuator = Arc::new(MissingSecretActuator);
    let token = create_test_api_key(&state).await;
    remove_pool(&state).await;

    let body = serde_json::json!({ "max_agents": 0, "secret_files": [{ "secret": "etl-tls" }] });
    let (status, put) = send(&state, "PUT", POOL_URI, &token, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{put}");

    let (status, got) = send(&state, "GET", POOL_URI, &token, None).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        got["problems"],
        serde_json::json!(["secret 'etl-tls' not found in namespace cloacina-tenant-public"]),
        "{got}"
    );

    let (status, list) = send(&state, "GET", "/v1/tenants/public/pools", &token, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().expect("items");
    let problems_of = |name: &str| {
        items
            .iter()
            .find(|p| p["pool"] == name)
            .map(|p| p["problems"].clone())
    };
    assert_eq!(
        problems_of("t1510-secrets")
            .unwrap()
            .as_array()
            .map(Vec::len),
        Some(1),
        "{list}"
    );
    assert_eq!(
        problems_of("default"),
        Some(serde_json::json!([])),
        "{list}"
    );

    remove_pool(&state).await;
}
