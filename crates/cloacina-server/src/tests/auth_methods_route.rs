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

//! CLOACINA-T-1522: `GET /v1/auth/methods` answers with no key, gives the
//! list of the operator in order, and leaves out `sso` when the server has
//! no OIDC sign-in.

use super::*;
use cloacina_api_types::LoginMethod::{Key, Password, Sso};

/// An OIDC relying party with fixed metadata: enough to set `state.oidc`.
/// The route never calls the issuer.
fn fixed_oidc_provider() -> Arc<crate::oidc::OidcProvider> {
    use openidconnect::core::{
        CoreJwsSigningAlgorithm, CoreProviderMetadata, CoreResponseType, CoreSubjectIdentifierType,
    };
    use openidconnect::{
        AuthUrl, EmptyAdditionalProviderMetadata, IssuerUrl, JsonWebKeySetUrl, ResponseTypes,
    };
    let metadata = CoreProviderMetadata::new(
        IssuerUrl::new("https://idp.example.com".into()).unwrap(),
        AuthUrl::new("https://idp.example.com/auth".into()).unwrap(),
        JsonWebKeySetUrl::new("https://idp.example.com/jwks".into()).unwrap(),
        vec![ResponseTypes::new(vec![CoreResponseType::Code])],
        vec![CoreSubjectIdentifierType::Public],
        vec![CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256],
        EmptyAdditionalProviderMetadata {},
    );
    Arc::new(crate::oidc::OidcProvider {
        metadata,
        config: crate::oidc::OidcConfig {
            issuer_url: "https://idp.example.com".into(),
            client_id: "cloacina".into(),
            client_secret: "secret".into(),
            redirect_uri: "http://localhost:8080/v1/auth/callback".into(),
            scopes: vec!["openid".into()],
        },
        http: openidconnect::reqwest::Client::new(),
    })
}

async fn methods_of(state: AppState) -> (StatusCode, serde_json::Value) {
    let request = axum::http::Request::builder()
        .method("GET")
        .uri("/v1/auth/methods")
        .body(Body::empty())
        .unwrap();
    send_request(build_router(state), request).await
}

#[tokio::test]
#[serial]
async fn with_no_list_the_route_gives_the_tabs_of_before() {
    let mut state = test_state().await;
    state.oidc = Some(fixed_oidc_provider());
    let (status, body) = methods_of(state).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"methods": ["password", "key", "sso"], "default": "key"})
    );
}

#[tokio::test]
#[serial]
async fn without_oidc_the_route_leaves_out_sso() {
    let mut state = test_state().await;
    let (status, body) = methods_of(state.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"methods": ["password", "key"], "default": "key"})
    );

    state.ui_login_methods = Some(vec![Sso, Password].into());
    let (_, body) = methods_of(state).await;
    assert_eq!(
        body,
        serde_json::json!({"methods": ["password"], "default": "password"})
    );
}

#[tokio::test]
#[serial]
async fn with_a_list_the_route_gives_it_in_order() {
    let mut state = test_state().await;
    state.oidc = Some(fixed_oidc_provider());
    state.ui_login_methods = Some(vec![Sso, Password].into());
    let (status, body) = methods_of(state.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({"methods": ["sso", "password"], "default": "sso"})
    );

    // `key` can be hidden too; the key routes stay on.
    state.ui_login_methods = Some(vec![Password, Key].into());
    let (_, body) = methods_of(state).await;
    assert_eq!(
        body,
        serde_json::json!({"methods": ["password", "key"], "default": "password"})
    );
}
