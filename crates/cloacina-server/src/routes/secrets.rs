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

//! The secret endpoints of a tenant: create, read, rotate, delete
//! (COLLIERY-I-0132 / CLOACINA-T-0862).
//!
//! The reads are in the tenant and give metadata only (REQ-002 / NFR-001).
//! Create and rotate accept a `{field: value}` map in the request body.
//! **No read endpoint ever returns a plaintext or ciphertext value.** List
//! and get return names and timestamps only. [`cloacina::security::SecretStore`] has
//! the encryption at rest and the DEK of each tenant. These handlers are the
//! HTTP surface on it. They use the `org_id` that comes from the tenant
//! ([`cloacina::security::tenant_org_id`]).
//!
//! The list also names the workflow secrets of the tenants file
//! (CLOACINA-T-1518), with `kind: "kubernetes"`: the Kubernetes Secret and
//! the packages, never a value. No route writes them, and a stored secret
//! cannot take the name of one (409 `workflow_secret_exists`).
//!
//! All routes need `secrets.manage` in the tenant of the path. Thus, before a
//! handler runs, the caller has access only to `{tenant_id}`, and holds that
//! permission.

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use tracing::warn;

use cloacina::security::{SecretError, SecretMetadata, SecretStore, SecretStoreResolver};
use cloacina_api_types::{
    CreateSecretRequest, ListResponse, RotateSecretRequest, SECRET_KIND_KUBERNETES,
    SECRET_KIND_STORED, SecretDeletedResponse, SecretMetadataResponse,
};
use cloacina_service_dal::workflow_secret_refs::WorkflowSecretRef;

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::json_body::ApiJson;
use crate::tenants_file::guard::{self, Write};
use cloacina_service_dal::ServiceDal;

/// Maps the [`SecretMetadata`] of the engine to the wire type: names and
/// timestamps only, never a value.
fn to_metadata_response(m: SecretMetadata) -> SecretMetadataResponse {
    SecretMetadataResponse {
        id: m.id.to_string(),
        name: m.name,
        field_names: m.field_names,
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
        kind: SECRET_KIND_STORED.to_string(),
        k8s_secret: None,
        packages: None,
    }
}

/// Maps a workflow secret of the tenants file to the wire type
/// (CLOACINA-T-1518): its name, its Kubernetes Secret and its packages. The
/// server never reads the Secret, so it knows no field names and no value.
fn workflow_secret_response(r: WorkflowSecretRef) -> SecretMetadataResponse {
    SecretMetadataResponse {
        id: format!("workflow-secret:{}", r.name),
        name: r.name,
        field_names: Vec::new(),
        created_at: r.created_at.to_rfc3339(),
        updated_at: r.updated_at.to_rfc3339(),
        kind: SECRET_KIND_KUBERNETES.to_string(),
        k8s_secret: Some(r.k8s_secret),
        packages: Some(r.packages),
    }
}

/// The workflow secrets of the tenant (CLOACINA-T-1518). Names only.
async fn workflow_secrets(
    state: &AppState,
    tenant_id: &str,
    names: Option<&[String]>,
) -> Result<Vec<WorkflowSecretRef>, ApiError> {
    let dal = cloacina::dal::DAL::new(state.database.clone());
    let refs = dal.workflow_secret_refs(tenant_id);
    match names {
        Some(names) => refs.get_many(names).await,
        None => refs.list().await,
    }
    .map_err(|e| {
        warn!("secrets: workflow secrets of tenant '{tenant_id}' not read: {e}");
        ApiError::internal("failed to read the workflow secrets")
    })
}

/// Reads and parses the server KEK, or gives a 503. The caller can show it as
/// "secrets not configured on this deployment".
fn server_kek() -> Result<Vec<u8>, ApiError> {
    SecretStoreResolver::kek_from_env().map_err(|e| {
        warn!("secrets: server KEK unavailable: {e}");
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "secrets_not_configured",
            "secrets are not configured on this server (CLOACINA_SECRET_KEK unset or invalid)",
        )
    })
}

/// Makes a [`SecretStore`] for one tenant, on the tenant's own schema.
async fn tenant_store(state: &AppState, tenant_id: &str) -> Result<SecretStore, ApiError> {
    let db = state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
        .map_err(|e| {
            warn!("secrets: could not open tenant '{tenant_id}' database: {e}");
            ApiError::internal("failed to open tenant database")
        })?;
    Ok(SecretStore::new(cloacina::dal::DAL::new(db)))
}

/// Maps a [`SecretError`] onto the standard HTTP envelopes. These messages
/// never hold plaintext, because the store never puts a value in an error.
fn map_secret_error(e: SecretError) -> ApiError {
    match e {
        SecretError::NotFound(name) => {
            ApiError::not_found("secret_not_found", format!("secret not found: {name}"))
        }
        SecretError::DuplicateName(name) => ApiError::new(
            StatusCode::CONFLICT,
            "secret_exists",
            format!("a secret named '{name}' already exists in this tenant"),
        ),
        other => {
            warn!("secrets: store error: {other}");
            ApiError::internal("secret store error")
        }
    }
}

/// `POST /v1/tenants/{tenant_id}/secrets`: makes a secret from a field map.
/// Returns metadata only.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/secrets",
    summary = "Create a secret",
    description = "Stores a map of fields under a name. The answer holds the metadata only; no route returns a value.",
    tag = "secrets",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    request_body = CreateSecretRequest,
    responses(
        (status = 201, description = "Secret created. Metadata only, no values", body = SecretMetadataResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "A secret of that name already exists, or the tenants file declares or declared a workflow secret of that name (platform admins are refused too). Codes: `secret_exists`, `workflow_secret_exists`, `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "Secrets not configured on this server. Codes: `secrets_not_configured`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn create_secret(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    ApiJson(body): ApiJson<CreateSecretRequest>,
) -> impl IntoResponse {
    let declared = Write::Secret {
        tenant: &tenant_id,
        name: &body.name,
    };
    if let Err(e) = guard::guard(&state, declared).await {
        return e.into_response();
    }
    let kek = match server_kek() {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let store = match tenant_store(&state, &tenant_id).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    // CLOACINA-T-1518: a name is a stored secret or a workflow secret of
    // the tenants file, not both.
    match workflow_secrets(&state, &tenant_id, Some(std::slice::from_ref(&body.name))).await {
        Ok(found) if !found.is_empty() => {
            return ApiError::new(
                StatusCode::CONFLICT,
                "workflow_secret_exists",
                format!(
                    "the tenants file declares a workflow secret named '{}' in this tenant; \
                     a name is a stored secret or a workflow secret, not both",
                    body.name
                ),
            )
            .into_response();
        }
        Ok(_) => {}
        Err(e) => return e.into_response(),
    }
    let org_id = cloacina::security::tenant_org_id(&tenant_id);

    match store
        .create_secret(org_id, &body.name, &body.fields, &kek)
        .await
    {
        Ok(meta) => {
            // The name only: never the fields or their values.
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::SECRET_CREATE, body.name.as_str()),
            );
            (StatusCode::CREATED, Json(to_metadata_response(meta))).into_response()
        }
        Err(e) => map_secret_error(e).into_response(),
    }
}

/// `PUT /v1/tenants/{tenant_id}/secrets/{name}`: replaces the values of a
/// secret in place (D-8/OQ-5). Returns metadata only. The next fire sees the
/// new value.
#[utoipa::path(
    put,
    path = "/v1/tenants/{tenant_id}/secrets/{name}",
    summary = "Rotate a secret",
    description = "Replaces the values of the secret in place. The next run that binds it reads the new values.",
    tag = "secrets",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Secret name"),
    ),
    request_body = RotateSecretRequest,
    responses(
        (status = 200, description = "Secret rotated. Metadata only, no values", body = SecretMetadataResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Secret not found in this tenant. Codes: `secret_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares a workflow secret of that name. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "Secrets not configured on this server. Codes: `secrets_not_configured`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn rotate_secret(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<RotateSecretRequest>,
) -> impl IntoResponse {
    let declared = Write::Secret {
        tenant: &tenant_id,
        name: &name,
    };
    if let Err(e) = guard::guard(&state, declared).await {
        return e.into_response();
    }
    let kek = match server_kek() {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let store = match tenant_store(&state, &tenant_id).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let org_id = cloacina::security::tenant_org_id(&tenant_id);

    match store.rotate_secret(org_id, &name, &body.fields, &kek).await {
        Ok(meta) => {
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::SECRET_ROTATE, name.as_str()),
            );
            Json(to_metadata_response(meta)).into_response()
        }
        Err(e) => map_secret_error(e).into_response(),
    }
}

/// `GET /v1/tenants/{tenant_id}/secrets`: lists the secret metadata. **No
/// values.**
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/secrets",
    summary = "List the secrets of a tenant",
    description = "The name, the field names and the times of each secret, with `kind: \"stored\"`. Each workflow secret of the tenants file follows with `kind: \"kubernetes\"`, the name of its Kubernetes Secret and its packages. No values.",
    tag = "secrets",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    responses(
        (status = 200, description = "Secret metadata (names + timestamps only)", body = ListResponse<SecretMetadataResponse>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "Secrets not configured on this server, and the tenant has no workflow secret. Codes: `secrets_not_configured`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_secrets(
    State(state): State<AppState>,
    Path(tenant_id): Path<String>,
) -> impl IntoResponse {
    // CLOACINA-T-1518: the workflow secrets need no KEK.
    let workflow = match workflow_secrets(&state, &tenant_id, None).await {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    // list needs no KEK (metadata is stored in plaintext columns), but with
    // no workflow secret it still requires secrets to be configured, so the
    // behavior is consistent with the rest.
    if workflow.is_empty()
        && let Err(e) = server_kek()
    {
        return e.into_response();
    }
    let store = match tenant_store(&state, &tenant_id).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let org_id = cloacina::security::tenant_org_id(&tenant_id);

    match store.list_secrets_metadata(org_id).await {
        Ok(list) => {
            let items: Vec<SecretMetadataResponse> = list
                .into_iter()
                .map(to_metadata_response)
                .chain(workflow.into_iter().map(workflow_secret_response))
                .collect();
            Json(ListResponse::new(items)).into_response()
        }
        Err(e) => map_secret_error(e).into_response(),
    }
}

/// `GET /v1/tenants/{tenant_id}/secrets/{name}`: the metadata of one secret.
/// **No values.**
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/secrets/{name}",
    summary = "Read the metadata of a secret",
    description = "No values.",
    tag = "secrets",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Secret name"),
    ),
    responses(
        (status = 200, description = "Secret metadata (names + timestamps only)", body = SecretMetadataResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Secret not found in this tenant. Codes: `secret_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "Secrets not configured on this server. Codes: `secrets_not_configured`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_secret(
    State(state): State<AppState>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Err(e) = server_kek() {
        return e.into_response();
    }
    let store = match tenant_store(&state, &tenant_id).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let org_id = cloacina::security::tenant_org_id(&tenant_id);

    match store.get_secret_metadata(org_id, &name).await {
        Ok(meta) => Json(to_metadata_response(meta)).into_response(),
        Err(e) => map_secret_error(e).into_response(),
    }
}

/// `DELETE /v1/tenants/{tenant_id}/secrets/{name}`: deletes a secret.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/secrets/{name}",
    summary = "Delete a secret",
    description = "Deletes the secret and its values.",
    tag = "secrets",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Secret name"),
    ),
    responses(
        (status = 200, description = "Secret deleted", body = SecretDeletedResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Secret not found in this tenant. Codes: `secret_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The tenants file declares a workflow secret of that name. Platform admins are refused too. Codes: `declared_in_tenants_file`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
        (status = 503, description = "Secrets not configured on this server. Codes: `secrets_not_configured`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn delete_secret(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let declared = Write::Secret {
        tenant: &tenant_id,
        name: &name,
    };
    if let Err(e) = guard::guard(&state, declared).await {
        return e.into_response();
    }
    if let Err(e) = server_kek() {
        return e.into_response();
    }
    let store = match tenant_store(&state, &tenant_id).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let org_id = cloacina::security::tenant_org_id(&tenant_id);

    match store.delete_secret(org_id, &name).await {
        Ok(()) => {
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::SECRET_DELETE, name.as_str()),
            );
            Json(SecretDeletedResponse {
                status: "deleted".to_string(),
                name,
            })
            .into_response()
        }
        Err(e) => map_secret_error(e).into_response(),
    }
}
