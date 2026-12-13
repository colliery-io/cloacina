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

//! The checks of the settings that run before any heavy start-up work, and
//! the process-wide set-up that follows them.

use anyhow::Result;

use crate::ServerRunConfig;

/// Checks the settings that stop the start before it does work. They are
/// the CORS settings, the route coverage of the authorization table, and the
/// OIDC map. It gives the CORS layer, or `None` when CORS is off.
///
/// # Errors
///
/// It gives an error when a CORS value does not parse. It gives an error when
/// a route has no row in the authorization table, or when a rule of
/// `CLOACINA_OIDC_MAP` is not valid.
pub(crate) fn check(config: &ServerRunConfig) -> Result<Option<tower_http::cors::CorsLayer>> {
    // Validate CORS config before any heavy startup work.
    let cors_layer = config.cors.layer()?;
    // CLOACINA-A-0018: `--require-signatures` with no `--verification-org-id`
    // is a valid posture. Each tenant then trusts only its own keys.
    // CLOACINA-T-1055: every route has a row in the authorization table, or
    // the server does not start. Checked before any heavy start-up work.
    crate::check_route_coverage(&crate::routes::authz::build_authz_table())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    // A rule of the OIDC map that does not parse (CLOACINA-T-1231), or with a
    // role that is not `read`, `write` or `admin`, stops the start: to skip
    // it would change which rule wins.
    crate::oidc::MappingPolicy::check(&std::env::var("CLOACINA_OIDC_MAP").unwrap_or_default())
        .map_err(|e| anyhow::anyhow!("CLOACINA_OIDC_MAP: {e}"))?;
    Ok(cors_layer)
}

/// Sets the process-wide state of the server: the strict `search_path`
/// check, and the Python runtime of the reconciler.
pub(crate) fn prepare_process() {
    // CLOACINA-T-0582: enable strict search_path checking on the server.
    // Adds a `current_schema()` round-trip on every tenant-scoped
    // connection acquire, catching silent search_path drift. The daemon
    // (single-tenant per ADR-0005) leaves this off to avoid the cost.
    cloacina::database::connection::set_strict_search_path(true);

    // Register the Python runtime in cloacina core's dispatch slot so the
    // reconciler can load uploaded Python-language packages. The compiler
    // service deliberately never does this — it has no business touching
    // Python. See CLOACINA-T-0529.
    cloacina_python::install();
}
