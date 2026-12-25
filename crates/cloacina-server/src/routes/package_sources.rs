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

//! The package sources of a tenant (CLOACINA-T-1483):
//! `GET /v1/tenants/{tenant_id}/package-sources`, and `PUT` and `DELETE`
//! `/v1/tenants/{tenant_id}/package-sources/{name}`.
//!
//! AuthZ (the authorization table): `settings.manage`, which the role
//! `admin` of the tenant and the platform admin flag hold.
//!
//! A credential is write-only: no answer, log, error or audit row holds it.
//! The builds get the sources at their next start (see
//! [`crate::package_sources`]).

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::warn;

use cloacina_api_types::{
    ListResponse, PackageSourceDeletedResponse, PackageSourceInfo, SetPackageSourceRequest,
};

use crate::AppState;
use crate::package_sources::{self as sources, SourceError};
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;
use cloacina_service_dal::ServiceDal;

/// The HTTP envelope of a [`SourceError`]. Its message names a source and a
/// field, never a credential.
fn map_error(e: SourceError) -> ApiError {
    match e {
        SourceError::Invalid(m) => ApiError::bad_request("invalid_package_source", m),
        SourceError::Conflict(m) => ApiError::conflict("package_source_conflict", m),
        SourceError::NoKey(_) => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "secrets_not_configured",
            e.to_string(),
        ),
        SourceError::Stored(m) => {
            warn!("package sources: {m}");
            ApiError::internal("a stored package source does not read")
        }
    }
}

fn dal(state: &AppState) -> cloacina::dal::DAL {
    cloacina::dal::DAL::new(state.database.clone())
}

fn db_error(e: impl std::fmt::Display) -> ApiError {
    warn!("package sources: database error: {e}");
    ApiError::internal("failed to read or write the package sources")
}

/// `GET /v1/tenants/{tenant_id}/package-sources`.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/package-sources",
    summary = "List the package sources of a tenant",
    description = "The private git hosts, cargo registries and Python index that the builds of the tenant fetch from. No credential: `has_credential` says whether a source has one.",
    tag = "tenants",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "The package sources of the tenant, by name", body = ListResponse<PackageSourceInfo>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_package_sources(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    let rows = match dal(&state).tenant_package_sources().list(&tenant_id).await {
        Ok(rows) => rows,
        Err(e) => return db_error(e).into_response(),
    };
    match rows
        .iter()
        .map(sources::info)
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(items) => Json(ListResponse::new(items)).into_response(),
        Err(e) => map_error(e).into_response(),
    }
}

/// `PUT /v1/tenants/{tenant_id}/package-sources/{name}`.
#[utoipa::path(
    put,
    path = "/v1/tenants/{tenant_id}/package-sources/{name}",
    summary = "Set a package source of a tenant",
    description = "Sets the source of this name, or replaces each of its fields. The server encrypts a credential with its secrets key; a source with a URL alone needs no key. The next build of the tenant gets the sources.",
    tag = "tenants",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Source name. For a cargo registry, the registry name"),
    ),
    request_body = SetPackageSourceRequest,
    responses(
        (status = 200, description = "Source stored. No credential", body = PackageSourceInfo),
        (status = 400, description = "The body or the name is not valid. Codes: `invalid_request`, `invalid_package_source`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "Another source has this host, or the tenant has a Python index of another name. Codes: `package_source_conflict`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "The source has a credential, and the server has no secrets key. Codes: `secrets_not_configured`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn set_package_source(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<SetPackageSourceRequest>,
) -> impl IntoResponse {
    let source = match sources::source_from_request(&name, body) {
        Ok(s) => s,
        Err(e) => return map_error(e).into_response(),
    };
    let dal = dal(&state);
    let rows = match dal.tenant_package_sources().list(&tenant_id).await {
        Ok(rows) => rows,
        Err(e) => return db_error(e).into_response(),
    };
    let mut others = Vec::new();
    for row in rows.iter().filter(|r| r.name != name) {
        match sources::row_settings(row) {
            Ok((kind, settings)) => others.push((row.name.clone(), kind, settings)),
            Err(e) => return map_error(e).into_response(),
        }
    }
    if let Err(e) = sources::check_clash(&source, &others) {
        return map_error(e).into_response();
    }
    let kek = sources::server_kek();
    let (kind, settings, sealed) = match sources::seal(&tenant_id, &source, kek.as_deref()) {
        Ok(v) => v,
        Err(e) => return map_error(e).into_response(),
    };
    let row = match dal
        .tenant_package_sources()
        .put(&tenant_id, &name, &kind, &settings, sealed)
        .await
    {
        Ok(row) => row,
        Err(e) => return db_error(e).into_response(),
    };
    // The name, the kind and whether a credential was set: never a value.
    audit_record::note(
        Some(&tenant_id),
        AuditEvent::ok(audit_record::actions::PACKAGE_SOURCE_SET, name.as_str()).detail(
            serde_json::json!({
                "kind": kind,
                "has_credential": row.encrypted_credential.is_some(),
            }),
        ),
    );
    match sources::info(&row) {
        Ok(info) => Json(info).into_response(),
        Err(e) => map_error(e).into_response(),
    }
}

/// `DELETE /v1/tenants/{tenant_id}/package-sources/{name}`.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/package-sources/{name}",
    summary = "Remove a package source of a tenant",
    description = "Removes the source and its credential. The next build of the tenant does not get it.",
    tag = "tenants",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Source name"),
    ),
    responses(
        (status = 200, description = "Source removed", body = PackageSourceDeletedResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "The tenant has no source of this name. Codes: `package_source_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn delete_package_source(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    match dal(&state)
        .tenant_package_sources()
        .delete(&tenant_id, &name)
        .await
    {
        Ok(true) => {
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::PACKAGE_SOURCE_DELETE, name.as_str()),
            );
            Json(PackageSourceDeletedResponse {
                status: "deleted".to_string(),
                name,
            })
            .into_response()
        }
        Ok(false) => ApiError::not_found(
            "package_source_not_found",
            format!("the tenant has no package source named '{name}'"),
        )
        .into_response(),
        Err(e) => db_error(e).into_response(),
    }
}
