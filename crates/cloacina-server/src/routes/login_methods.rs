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

//! `GET /v1/auth/methods`: the sign-in tabs of the UI connect page
//! (CLOACINA-T-1522).
//!
//! **Public**: the connect page reads it before the user has a key. The
//! operator sets the list with `--ui-login-methods`
//! (`CLOACINA_UI_LOGIN_METHODS`). The list chooses what the UI shows. It
//! does not turn off a sign-in route: an API key works against the API in
//! each case.

use std::sync::{Arc, OnceLock};

use axum::extract::State;
use axum::response::Json;
use cloacina_api_types::{AuthMethodsResponse, LoginMethod};

use crate::AppState;

static UI_LOGIN_METHODS: OnceLock<Arc<[LoginMethod]>> = OnceLock::new();

/// Keep the list of `--ui-login-methods`. The start calls it once, before it
/// builds the server. A second call changes nothing.
pub fn install(methods: Vec<LoginMethod>) {
    let _ = UI_LOGIN_METHODS.set(methods.into());
}

/// The list kept by [`install`]. `None`: the operator set no list.
pub fn installed() -> Option<Arc<[LoginMethod]>> {
    UI_LOGIN_METHODS.get().cloned()
}

/// `GET /v1/auth/methods`: the sign-in methods that the connect page shows.
#[utoipa::path(
    get,
    path = "/v1/auth/methods",
    summary = "The sign-in methods of the UI",
    description = "The sign-in methods that the connect page of the UI shows, in the order of its tabs, and the tab that it opens on. The operator sets the list with `CLOACINA_UI_LOGIN_METHODS`. With no list, the answer is `password`, `key` and `sso`, and the page opens on `key`. `sso` is not in the answer when the server has no OIDC sign-in. The list does not turn off a sign-in route.",
    tag = "auth",
    responses(
        (status = 200, description = "The sign-in methods, in the order of the tabs", body = AuthMethodsResponse),
    ),
)]
pub async fn auth_methods(State(state): State<AppState>) -> Json<AuthMethodsResponse> {
    Json(AuthMethodsResponse::new(
        state.ui_login_methods.as_deref(),
        state.oidc.is_some(),
    ))
}
