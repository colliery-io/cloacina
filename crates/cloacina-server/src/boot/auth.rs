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

//! The OIDC sign-in of the server.

use super::LOG_TARGET;
use std::sync::Arc;

use cloacina::database::Database;
use tracing::{info, warn};

/// The OIDC sign-in of the server.
pub(crate) struct OidcSetup {
    /// The discovered OIDC provider, or `None` when OIDC sign-in is off.
    pub(crate) provider: Option<Arc<crate::oidc::OidcProvider>>,
    /// The state of the login flows, in the database.
    pub(crate) login: Arc<crate::oidc::LoginFlowStore>,
}

/// Discovers the OIDC issuer when the operator sets one. A discovery that fails
/// turns OIDC sign-in off and does not stop the start.
// Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn discover_oidc(admin_database: &Database) -> OidcSetup {
    // CLOACINA-T-0789/0790: discover the OIDC issuer at startup if configured.
    // Discovery failure (e.g. issuer unreachable) disables OIDC login rather
    // than failing the whole server — API-key + local auth still work.
    let oidc_provider = match crate::oidc::OidcConfig::from_env() {
        Some(cfg) => match crate::oidc::OidcProvider::discover(cfg).await {
            Ok(p) => {
                info!(target: LOG_TARGET, "OIDC relying party configured and discovered");
                Some(p)
            }
            Err(e) => {
                warn!(target: LOG_TARGET, "OIDC configured but discovery failed ({e}); OIDC login disabled");
                None
            }
        },
        None => None,
    };
    // CLOACINA-T-1522: the connect page leaves out an `sso` tab when the
    // server has no OIDC sign-in. Say so at start.
    if oidc_provider.is_none()
        && crate::routes::login_methods::installed()
            .is_some_and(|m| m.contains(&cloacina_api_types::LoginMethod::Sso))
    {
        warn!(target: LOG_TARGET,
            "--ui-login-methods lists sso, but the server has no OIDC sign-in; \
             the connect page does not show the SSO tab"
        );
    }
    // CLOACINA-T-0801: Postgres-backed login-flow state (multi-replica safe).
    let oidc_login = Arc::new(crate::oidc::LoginFlowStore::with_db(
        admin_database.clone(),
        std::time::Duration::from_secs(600),
    ));
    OidcSetup {
        provider: oidc_provider,
        login: oidc_login,
    }
}
