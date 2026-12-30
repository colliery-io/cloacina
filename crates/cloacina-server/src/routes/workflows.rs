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

//! The workflow package API: upload, list, get and delete the `.cloacina`
//! packages of a tenant.

use axum::{
    Extension, Json,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use tracing::{info, warn};

use cloacina::dal::UnifiedRegistryStorage;
use cloacina::registry::traits::WorkflowRegistry;
use cloacina::registry::workflow_registry::{PackageVersionDelete, WorkflowRegistryImpl};
use cloacina::security::audit;
use cloacina_api_types::{
    ListResponse, ListWorkflowsQuery, PackageNeedingNewBuild, TenantListResponse,
    WorkflowDeletedResponse, WorkflowDetail, WorkflowPauseResponse, WorkflowSourceFile,
    WorkflowSourceResponse, WorkflowSummary, WorkflowTaskNode, WorkflowUploadedResponse,
    WorkflowVersionActivatedResponse, WorkflowVersionSummary,
};

use crate::AppState;
use crate::routes::audit::{self as audit_record, AuditEvent};
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;
use crate::routes::instances::wake_cron_scheduler;

/// POST /tenants/:tenant_id/workflows: a multipart upload of a `.cloacina`
/// source package.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/workflows",
    summary = "Upload a workflow package",
    description = "A multipart upload of a `.cloacina` package, with its detached signature when the server requires signed packages. The compiler builds it after the upload; the package runs once the build succeeds.",
    tag = "workflows",
    params(("tenant_id" = String, Path, description = "Tenant identifier")),
    request_body(
        content = crate::openapi::PackageUploadForm,
        content_type = "multipart/form-data",
        description = "The `file` field is the .cloacina package. The optional `signature` field is its detached signature; a server that requires signed packages refuses an upload without it"
    ),
    responses(
        (status = 201, description = "Package registered", body = WorkflowUploadedResponse),
        (status = 400, description = "The package or the multipart body is not valid, the signature is not a detached signature, or the registry refused the package. Codes: `invalid_request`, `malformed_signature`, `python_dependencies_not_locked`, `dirty_package`, `build_limits_refused`, `upload_failed`. `dirty_package`: the tenant's setting `refuse_dirty_packages` is on and the package's `[metadata] source` has `dirty = true`. `build_limits_refused`: the package's `[metadata.build]` asks for more than the server's cap, or a build request above its limit; the message names the value and the cap.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key may not publish here, or the signature check refused the upload. Codes: `tenant_access_denied`, `insufficient_permissions`, `invalid_signature`, `package_tampered`, `signature_required`, `signature_verification_error`, `signer_revoked`, `untrusted_signer`.", body = cloacina_api_types::ErrorBody),
        (status = 413, description = "The package is larger than the upload limit (`--max-package-bytes`). Codes: `package_too_large`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
// Cognitive complexity 81 (limit 25), 25 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn upload_workflow(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> impl IntoResponse {
    // CLOACINA-T-1048: refuse an upload over the limit with its size and the
    // limit, before the body is read.
    let limit = crate::upload_limit::max_package_bytes();
    let declared = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if let Some(size) = declared
        && size > limit.saturating_add(crate::upload_limit::MULTIPART_OVERHEAD_BYTES)
    {
        return package_too_large(Some(size), limit).into_response();
    }

    // Extract the file and the signature from multipart
    let UploadFields {
        file: package_data,
        signature: signature_field,
    } = match extract_upload_fields(&mut multipart).await {
        Ok(fields) => fields,
        Err(UploadFieldError::TooLarge) => {
            return package_too_large(declared, limit).into_response();
        }
        Err(UploadFieldError::Invalid(msg)) => {
            return ApiError::bad_request("invalid_request", msg).into_response();
        }
        Err(UploadFieldError::MalformedSignature(msg)) => {
            return ApiError::bad_request("malformed_signature", msg).into_response();
        }
    };
    if package_data.len() as u64 > limit {
        return package_too_large(Some(package_data.len() as u64), limit).into_response();
    }

    if package_data.is_empty() {
        return ApiError::bad_request("invalid_request", "empty package file").into_response();
    }

    // Signature verification at upload time (CLOACINA-T-0557; CLOACINA-A-0018;
    // CLOACINA-T-1062).
    //
    // The signature comes with the archive, as the `signature` field: a
    // detached signature (Ed25519 over the SHA-256 of the archive). It is
    // checked against the bytes of this request. The signer must be a live
    // trusted key of the tenant in the path, or of the server-wide org if one
    // is set (`--verification-org-id`). The tenant's org is asked first.
    //
    // With `require_signatures` on, an upload with no signature is refused.
    // With it off, an upload with no signature passes, and a signature that
    // is sent is checked all the same: a bad one is refused.
    let tenant_org = cloacina::security::tenant_org_id(&tenant_id);
    // COLLIERY-I-0102 / CLOACINA-T-0568: route both success and failure through the
    // structured audit log so deployments with a centralised log pipeline
    // get a single, parseable record per upload. The human-readable
    // info!/warn! lines stay because they carry message-level context
    // operators tail in real time.
    let audit_path = format!("upload:tenant={}", tenant_id);
    let verified_signature = match signature_field {
        None if state.security_config.require_signatures => {
            let msg = "this server requires signed packages and the upload has no \
                       'signature' field; sign the package and send its signature";
            warn!("Package upload refused: no signature (tenant '{tenant_id}')");
            audit::log_package_load_failure(tenant_org, &audit_path, msg, "signature_required");
            return ApiError::forbidden("signature_required", msg).into_response();
        }
        None => None,
        Some(signature) => {
            let mut orgs = vec![tenant_org];
            if let Some(server_org) = state.security_config.verification_org_id
                && server_org != tenant_org
            {
                orgs.push(server_org);
            }
            let key_manager = cloacina::security::DbKeyManager::new(cloacina::dal::DAL::new(
                state.database.clone(),
            ));
            match cloacina::security::verify_detached_signature_for_orgs(
                &package_data,
                &signature,
                &orgs,
                &key_manager,
            )
            .await
            {
                // `trusted_by` is the org whose key list held the signer.
                Ok((result, trusted_by)) => {
                    info!(
                        "Package signature verified: hash={} signer={} org={}",
                        result.package_hash, result.signer_fingerprint, trusted_by
                    );
                    audit::log_package_load_success(
                        trusted_by,
                        &audit_path,
                        &result.package_hash,
                        Some(&result.signer_fingerprint),
                        /* signature_verified */ true,
                    );
                    Some((signature, result, trusted_by))
                }
                Err(e) => {
                    warn!("Package signature verification failed: {}", e);
                    use cloacina::security::VerificationError;
                    let (status, code, msg) = match &e {
                        VerificationError::MalformedSignature { reason } => (
                            StatusCode::BAD_REQUEST,
                            "malformed_signature",
                            format!("the 'signature' field is not a signature: {reason}"),
                        ),
                        VerificationError::TamperedPackage { .. } => (
                            StatusCode::FORBIDDEN,
                            "package_tampered",
                            "package contents do not match the signed hash".to_string(),
                        ),
                        // The same answer for a key nobody trusts and a key
                        // that only another tenant trusts.
                        VerificationError::UntrustedSigner { fingerprint } => (
                            StatusCode::FORBIDDEN,
                            "untrusted_signer",
                            format!("package signed by untrusted key: {}", fingerprint),
                        ),
                        VerificationError::RevokedSigner { fingerprint } => (
                            StatusCode::FORBIDDEN,
                            "signer_revoked",
                            format!("package signed by a revoked key: {}", fingerprint),
                        ),
                        VerificationError::InvalidSignature => (
                            StatusCode::FORBIDDEN,
                            "invalid_signature",
                            "cryptographic signature verification failed".to_string(),
                        ),
                        _ => (
                            StatusCode::FORBIDDEN,
                            "signature_verification_error",
                            format!("{}", e),
                        ),
                    };
                    audit::log_package_load_failure(tenant_org, &audit_path, &e.to_string(), code);
                    return ApiError::new(status, code, msg).into_response();
                }
            }
        }
    };

    // Register via WorkflowRegistry
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };

    // CLOACINA-T-1372: the tenant's setting `refuse_dirty_packages`. A failed
    // read refuses the upload, before anything is stored.
    let refuse_dirty =
        match crate::routes::tenant_settings::refuses_dirty_packages(&state, &tenant_id).await {
            Ok(refuse) => refuse,
            Err(e) => return e.into_response(),
        };

    // CLOACINA-T-1062: the signature row goes where the package goes, the
    // tenant's schema, with the org whose keys accepted the signer. The
    // tenant's reconciler reads it there at load. It is stored before the
    // package, so a package is never in the registry without its row.
    let mut signature_detail = None;
    if let Some((signature, result, trusted_by)) = verified_signature {
        let row = match signature.to_signature_info() {
            Ok(row) => row,
            Err(e) => {
                return ApiError::bad_request("malformed_signature", e.to_string()).into_response();
            }
        };
        let signer =
            cloacina::security::DbPackageSigner::new(cloacina::dal::DAL::new(tenant_db.clone()));
        if let Err(e) = signer.store_signature_for_org(trusted_by, &row).await {
            return ApiError::internal_logged("store package signature failed", &e).into_response();
        }
        signature_detail = Some((result.signer_fingerprint, trusted_by));
    }
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let grants_db = tenant_db.clone();
    let mut registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        // CLOACINA-T-1485: the caps of `[metadata.build]`.
        Ok(r) => r
            .refuse_dirty_packages(refuse_dirty)
            .build_policy(state.build_policy.clone()),
        Err(e) => {
            warn!("Failed to create registry: {}", e);
            return ApiError::internal("internal registry error").into_response();
        }
    };

    let (content_hash, size_bytes) = (
        audit::package_content_hash(&package_data),
        package_data.len(),
    );
    match registry.register_workflow_package(package_data).await {
        Ok(package_id) => {
            let mut detail =
                audit_record::upload_detail(&registry, package_id, content_hash, size_bytes).await;
            // CLOACINA-T-1062: who signed the package, and whose keys said yes.
            if let Some((fingerprint, trusted_by)) = &signature_detail {
                detail["signer_fingerprint"] = fingerprint.as_str().into();
                detail["signer_trusted_by_org"] = trusted_by.to_string().into();
            }
            // CLOACINA-T-1123: the package keeps who published it. Each of
            // its runs is held to that principal's limit at the run start.
            let setter = crate::priority_authority::setter_of(&state.database, &_auth).await;
            let lookup = crate::priority_authority::PrincipalLookup {
                admin: state.database.clone(),
                oidc_policy: state.oidc_policy.clone(),
            };
            let priority_limit =
                crate::priority_authority::limit_now(&lookup, &tenant_id, &setter).await;
            if let Some(package_name) = detail["package_name"].as_str()
                && let Err(e) = cloacina::dal::DAL::new(grants_db)
                    .priority_grants()
                    .record(
                        cloacina::dal::unified::priority_grants::KIND_PACKAGE,
                        package_name,
                        &setter,
                        None,
                    )
                    .await
            {
                warn!(tenant = %tenant_id, package = %package_name, error = %e, "the publisher of the package was not recorded; its runs are held to the default of `write`");
            }
            detail["published_by"] = setter.by.clone().into();
            detail["priority_limit"] = priority_limit.into();
            let priority_notice = crate::priority_authority::upload_notice(priority_limit);
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(
                    audit_record::actions::PACKAGE_UPLOAD,
                    package_id.to_string(),
                )
                .detail(detail),
            );
            info!(
                "Uploaded workflow package for tenant '{}': {}",
                tenant_id, package_id
            );
            // CLOACINA-T-1031: the tenant's runner loads the package and
            // registers its schedules. Make sure it is live, so the publish
            // needs no other call. Best effort: the runner pass retries.
            if let Err(e) = crate::tenant_runner_cache::ensure_runner(&state, &tenant_id).await {
                warn!(
                    tenant = %tenant_id,
                    error = %e,
                    "tenant runner not started at upload; the runner pass retries"
                );
            }
            (
                StatusCode::CREATED,
                Json(WorkflowUploadedResponse {
                    package_id: package_id.to_string(),
                    tenant_id,
                    priority_limit: Some(priority_limit),
                    priority_notice,
                }),
            )
                .into_response()
        }
        Err(e) => {
            warn!(
                "Failed to register workflow for tenant '{}': {}",
                tenant_id, e
            );
            upload_error(&e).into_response()
        }
    }
}

/// The answer to a failed registration. A Python package with dependencies
/// that no valid lock file pins has a code of its own (CLOACINA-T-1097).
fn upload_error(e: &cloacina::registry::error::RegistryError) -> ApiError {
    match e {
        cloacina::registry::error::RegistryError::PythonDependenciesNotLocked { reason } => {
            ApiError::bad_request("python_dependencies_not_locked", reason.clone())
        }
        // CLOACINA-T-1372: the tenant refuses packages packed from a working
        // tree with changes that were not committed.
        cloacina::registry::error::RegistryError::DirtyPackage { .. } => {
            ApiError::bad_request("dirty_package", format!("{}", e))
        }
        // CLOACINA-T-1485: `[metadata.build]` over a cap of the server. The
        // message names the value and the cap.
        cloacina::registry::error::RegistryError::BuildLimitsRefused { .. } => {
            ApiError::bad_request("build_limits_refused", format!("{}", e))
        }
        _ => ApiError::bad_request("upload_failed", format!("{}", e)),
    }
}

/// The row of one package in the workflow list, with no uploader.
fn workflow_summary(
    w: cloacina::registry::types::WorkflowMetadata,
    build_status: String,
    interface: Option<&cloacina::registry::workflow_registry::InterfaceStatus>,
    load: Option<&cloacina::registry::workflow_registry::LoadState>,
) -> WorkflowSummary {
    let (plugin_interface_version, needs_new_build) = interface_fields(interface);
    WorkflowSummary {
        plugin_interface_version,
        needs_new_build,
        build_status: Some(build_status),
        load_status: load.and_then(|load| load.status(true)).map(str::to_string),
        load_error: load.and_then(|load| load.load_error.clone()),
        uploaded_by: None,
        id: w.id.to_string(),
        package_name: w.package_name,
        workflow_name: w.workflow_name,
        version: w.version,
        description: w.description,
        tasks: w.tasks,
        created_at: w.created_at.to_rfc3339(),
        paused: w.paused,
    }
}

/// The plugin interface of each build. Empty when the read fails.
async fn interface_statuses(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    tenant_id: &str,
) -> std::collections::HashMap<uuid::Uuid, cloacina::registry::workflow_registry::InterfaceStatus> {
    registry.interface_statuses().await.unwrap_or_else(|e| {
        warn!(tenant = %tenant_id, error = %e, "could not read the package interfaces");
        Default::default()
    })
}

/// What the last load of each version in service gave (CLOACINA-T-1665). Empty
/// when the read fails: the list then has no load status.
async fn load_states(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    tenant_id: &str,
) -> std::collections::HashMap<uuid::Uuid, cloacina::registry::workflow_registry::LoadState> {
    registry.load_states().await.unwrap_or_else(|e| {
        warn!(tenant = %tenant_id, error = %e, "could not read the load states");
        Default::default()
    })
}

/// GET /tenants/:tenant_id/workflows: lists the registered workflows.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows",
    summary = "List the workflows of a tenant",
    description = "The packages of the tenant that are in service: built and loaded. With `include_unbuilt=true` the list also has the packages with no version in service, each with its `build_status`.",
    tag = "workflows",
    params(("tenant_id" = String, Path, description = "Tenant identifier"), ListWorkflowsQuery),
    responses(
        (status = 200, description = "Registered workflows", body = TenantListResponse<WorkflowSummary>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_workflows(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path(tenant_id): Path<String>,
    Query(query): Query<ListWorkflowsQuery>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => return ApiError::internal_logged("list workflows failed", &e).into_response(),
    };

    // CLOACINA-T-1636: the packages with no version in service, on request.
    let unbuilt = if query.include_unbuilt {
        match registry.list_packages_not_in_service().await {
            Ok(rows) => rows,
            Err(e) => {
                return ApiError::internal_logged("list workflows failed", &e).into_response();
            }
        }
    } else {
        Vec::new()
    };

    match registry.list_workflows().await {
        Ok(workflows) => {
            let workflows: Vec<_> = workflows
                .into_iter()
                .map(|w| (w, "success".to_string()))
                .chain(unbuilt.into_iter().map(|p| (p.metadata, p.build_status)))
                .collect();
            let ids = workflows.iter().map(|(w, _)| w.id.to_string()).collect();
            let uploaders = audit_record::package_uploaders(&state, &tenant_id, ids).await;
            // CLOACINA-T-1085: the plugin interface of each build.
            let interfaces = interface_statuses(&registry, &tenant_id).await;
            let loads = load_states(&registry, &tenant_id).await;
            let items: Vec<WorkflowSummary> = workflows
                .into_iter()
                .map(|(w, build_status)| {
                    let id = w.id;
                    WorkflowSummary {
                        uploaded_by: uploaders.get(&id.to_string()).cloned(),
                        ..workflow_summary(w, build_status, interfaces.get(&id), loads.get(&id))
                    }
                })
                .collect();
            // CLOACINA-T-0594 / API-03: unified `{items, total}` envelope.
            Json(TenantListResponse::new(tenant_id, items)).into_response()
        }
        Err(e) => {
            warn!("Failed to list workflows for tenant '{}': {}", tenant_id, e);
            ApiError::internal_logged("list workflows failed", &e).into_response()
        }
    }
}

/// GET /packages/needs-new-build: the packages of all tenants that need a new
/// publish (CLOACINA-T-1085).
///
/// After a minor release that changes the plugin interface, each Rust package
/// built for the old interface gets one rebuild from its kept source. A
/// package that pins the old minor builds with the old interface again. This
/// route lists it with its tenant, name, version, both interface versions and
/// the step. A platform admin reads the list during an upgrade.
#[utoipa::path(
    get,
    path = "/v1/packages/needs-new-build",
    summary = "List packages that need a new publish",
    description = "The Rust packages of every tenant that were built for an older plugin interface and that a rebuild cannot move, because they pin the old minor release. The team changes the pin and publishes again.",
    tag = "workflows",
    responses(
        (status = 200, description = "Packages in service that need a new publish, across tenants", body = ListResponse<PackageNeedingNewBuild>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not a platform admin key, or its role lacks the permission. Codes: `admin_required`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_packages_needing_new_build(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
) -> impl IntoResponse {
    let mut tenants: Vec<String> = vec!["public".to_string()];
    match cloacina::database::DatabaseAdmin::new(state.database.clone())
        .list_tenant_schemas()
        .await
    {
        Ok(schemas) => tenants.extend(schemas.into_iter().filter(|s| s != "public")),
        Err(e) => {
            return ApiError::internal_logged("list tenant schemas failed", &e).into_response();
        }
    }
    let current = cloacina::fleet::PLUGIN_INTERFACE_VERSION;
    let mut items: Vec<PackageNeedingNewBuild> = Vec::new();
    for tenant_id in tenants {
        let db = match state
            .tenant_databases
            .resolve(&tenant_id, &state.database)
            .await
        {
            Ok(db) => db,
            Err(e) => {
                return ApiError::internal_logged("tenant database error", &e).into_response();
            }
        };
        let storage = UnifiedRegistryStorage::new(db.clone());
        let registry = match WorkflowRegistryImpl::new(storage, db) {
            Ok(r) => r,
            Err(e) => {
                return ApiError::internal_logged("list packages failed", &e).into_response();
            }
        };
        match registry.list_packages_needing_new_build().await {
            Ok(rows) => items.extend(rows.into_iter().map(|p| PackageNeedingNewBuild {
                tenant_id: tenant_id.clone(),
                id: p.id.to_string(),
                package_name: p.package_name,
                version: p.version,
                built_for: p.built_for,
                current,
                reason: p.reason,
            })),
            Err(e) => {
                return ApiError::internal_logged("list packages failed", &e).into_response();
            }
        }
    }
    Json(ListResponse::new(items)).into_response()
}

/// The API fields of the plugin interface of a row (CLOACINA-T-1085): its
/// version, and the mark of a package that needs a new publish.
fn interface_fields(
    status: Option<&cloacina::registry::workflow_registry::InterfaceStatus>,
) -> (Option<u32>, Option<cloacina_api_types::NeedsNewBuild>) {
    let Some(status) = status else {
        return (None, None);
    };
    let needs = status
        .needs_new_build
        .clone()
        .map(|reason| cloacina_api_types::NeedsNewBuild {
            reason,
            built_for: status.plugin_interface_version,
            current: cloacina::fleet::PLUGIN_INTERFACE_VERSION,
        });
    (status.plugin_interface_version, needs)
}

/// The interface fields of one row, for the detail route.
async fn interface_fields_of(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
) -> (Option<u32>, Option<cloacina_api_types::NeedsNewBuild>) {
    match registry.interface_status(package_id).await {
        Ok(status) => interface_fields(status.as_ref()),
        Err(e) => {
            warn!(package = %package_id, error = %e, "could not read the package interface");
            (None, None)
        }
    }
}

/// The workflow priority of a package: what its code declares, and what its
/// runs get now, cut to the limit of its publisher (CLOACINA-T-1123). `None`
/// when the server has not loaded the workflow (no build yet, or refused).
async fn package_priority(
    state: &AppState,
    tenant_id: &str,
    package_name: &str,
    workflow_name: &str,
) -> (Option<cloacina_api_types::PriorityGrant>, Option<String>) {
    let runtime = if tenant_id == "public" {
        state.runner.runtime()
    } else {
        std::sync::Arc::new(
            state
                .tenant_runners
                .shared_runtime()
                .scoped_to_tenant(tenant_id),
        )
    };
    let Some(workflow) = runtime.get_workflow(workflow_name) else {
        return (None, None);
    };
    let asked = workflow
        .priority()
        .unwrap_or(cloacina_api_types::DEFAULT_PRIORITY);
    let limit = match state
        .tenant_databases
        .resolve(tenant_id, &state.database)
        .await
    {
        Ok(db) => match cloacina::dal::DAL::new(db)
            .priority_grants()
            .get(
                cloacina::dal::unified::priority_grants::KIND_PACKAGE,
                package_name,
            )
            .await
        {
            Ok(Some(row)) => {
                let lookup = crate::priority_authority::PrincipalLookup {
                    admin: state.database.clone(),
                    oidc_policy: state.oidc_policy.clone(),
                };
                Some(crate::priority_authority::limit_now(&lookup, tenant_id, &row.setter()).await)
            }
            Ok(None) => crate::priority_authority::declared_priority_limit(),
            Err(e) => {
                warn!(tenant = %tenant_id, package = %package_name, error = %e, "the publisher of the package was not read");
                crate::priority_authority::declared_priority_limit()
            }
        },
        Err(e) => {
            warn!(tenant = %tenant_id, error = %e, "tenant database not resolved for the package priority");
            crate::priority_authority::declared_priority_limit()
        }
    };
    let grant = cloacina_api_types::PriorityGrant::held_to(asked, limit);
    let notice = grant.is_held().then(|| {
        format!(
            "the workflow declares priority {} and its runs get priority {}: {} is the highest \
             priority its publisher may set now",
            grant.asked, grant.given, grant.given
        )
    });
    (Some(grant), notice)
}

/// Why a server that loads packages from their metadata only does not load a
/// built package (CLOACINA-T-1075). The package has no metadata document yet,
/// or its compiler cannot describe it. `None` with single trust, for a package
/// with no build, and for a package with a document.
async fn not_loaded_reason(
    state: &AppState,
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
    build_status: &str,
) -> Option<String> {
    if state.package_load_mode != cloacina::registry::PackageLoadMode::MetadataOnly
        || build_status != "success"
    {
        return None;
    }
    let stored = match registry.get_package_description(package_id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => return None,
        Err(e) => {
            warn!(package = %package_id, error = %e, "could not read the metadata document");
            return None;
        }
    };
    if stored.document.is_some() {
        return None;
    }
    Some(match stored.describe_error {
        Some(reason) => format!(
            "the compiler could not describe this package ({reason}); this server loads \
             packages from their metadata only. Build the package again."
        ),
        None => "waiting for the tenant's compiler to describe this package; this server \
                 loads packages from their metadata only"
            .to_string(),
    })
}

/// How long a `pending` package waits before the detail gives a reason
/// (CLOACINA-T-1604). A compiler that runs claims the row at its next poll, so
/// a package that still waits after this time has no compiler.
const PENDING_GRACE_S: i64 = 60;

/// Why a `pending` package has no build yet (CLOACINA-T-1604). The server
/// keeps no list of compilers: a compiler writes to the database only while it
/// builds. So the reason is what the row shows: the package has waited longer
/// than [`PENDING_GRACE_S`], and a compiler builds the packages of one tenant.
/// `None` in the grace time, and for a package that is not `pending`. Also
/// `None` for a version that a newer one replaced (`superseded`: no compiler
/// builds it), and when the server starts the builds itself (`server_builds`).
fn pending_reason(
    tenant_id: &str,
    build_status: &str,
    superseded: bool,
    waited_s: i64,
    server_builds: bool,
) -> Option<String> {
    if build_status != "pending" || superseded || server_builds || waited_s < PENDING_GRACE_S {
        return None;
    }
    let waited = if waited_s < 120 {
        format!("{waited_s} seconds")
    } else {
        format!("{} minutes", waited_s / 60)
    };
    Some(format!(
        "no compiler has built this package in {waited}. A compiler builds the packages of one \
         tenant: make sure that a compiler runs for tenant '{tenant_id}' \
         (`cloacinactl compiler start --tenant-schema {tenant_id}`)."
    ))
}

/// The doc of the workflow, from the metadata document of the package
/// (CLOACINA-T-1531). `None` when the package has no document, or the
/// document has no workflow doc.
async fn workflow_doc_of(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    package_id: uuid::Uuid,
) -> Option<String> {
    match registry.get_package_description(package_id).await {
        Ok(stored) => stored?.document?.workflow_doc,
        Err(e) => {
            warn!(package = %package_id, error = %e, "could not read the metadata document");
            None
        }
    }
}

/// The workflow detail of one inspected package row. `with_priority` adds the
/// priority of the loaded workflow. That priority is of the version in
/// service, so the detail of another version has none.
async fn workflow_detail_of(
    state: &AppState,
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    tenant_id: String,
    ins: cloacina::registry::workflow_registry::InspectedPackage,
    with_priority: bool,
) -> WorkflowDetail {
    let id = ins.metadata.id;
    let (plugin_interface_version, needs_new_build) = interface_fields_of(registry, id).await;
    let (priority, priority_notice) = if with_priority {
        package_priority(
            state,
            &tenant_id,
            &ins.metadata.package_name,
            &ins.metadata.workflow_name,
        )
        .await
    } else {
        (None, None)
    };
    let waited_s = (chrono::Utc::now() - ins.metadata.created_at).num_seconds();
    let in_service = ins.build_status == "success" && !ins.superseded;
    let load_status = ins.load.status(in_service).map(str::to_string);
    WorkflowDetail {
        plugin_interface_version,
        needs_new_build,
        priority,
        priority_notice,
        pending_reason: pending_reason(
            &tenant_id,
            &ins.build_status,
            ins.superseded,
            waited_s,
            state.build_policy.is_some(),
        ),
        not_loaded_reason: not_loaded_reason(state, registry, id, &ins.build_status)
            .await
            .or_else(|| ins.load.load_error.clone()),
        load_status,
        load_error: ins.load.load_error,
        uploaded_by: audit_record::package_uploader(state, &tenant_id, id.to_string()).await,
        tenant_id,
        id: id.to_string(),
        package_name: ins.metadata.package_name,
        workflow_name: ins.metadata.workflow_name,
        version: ins.metadata.version,
        description: ins.metadata.description,
        workflow_doc: workflow_doc_of(registry, id).await,
        tasks: ins.metadata.tasks,
        task_graph: ins
            .metadata
            .task_graph
            .into_iter()
            .map(|n| WorkflowTaskNode {
                id: n.id,
                dependencies: n.dependencies,
                description: n.description,
                doc_what: n.doc_what,
                doc_why: n.doc_why,
            })
            .collect(),
        created_at: ins.metadata.created_at.to_rfc3339(),
        build_status: ins.build_status,
        build_error: ins.build_error,
        describe_error: ins.describe_error,
        source: ins.source,
        paused: ins.metadata.paused,
        declared_params: ins.metadata.declared_params,
    }
}

/// The package row that `name` names in a workflow route: the row of a package
/// UUID, or of a package name. For a name it is the version in service. A
/// package with no version in service gives its newest live row
/// (CLOACINA-T-1636). That row is the first version: it waits for its build,
/// is in the build, or failed. `None` when no live row has the name.
async fn package_id_of(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
) -> Result<Option<uuid::Uuid>, cloacina::registry::error::RegistryError> {
    if let Ok(id) = uuid::Uuid::parse_str(name) {
        return Ok(Some(id));
    }
    if let Some(w) = registry
        .list_workflows()
        .await?
        .into_iter()
        .find(|w| w.package_name == name)
    {
        return Ok(Some(w.id));
    }
    Ok(registry
        .list_packages_not_in_service()
        .await?
        .into_iter()
        .find(|p| p.metadata.package_name == name)
        .map(|p| p.metadata.id))
}

/// GET /tenants/:tenant_id/workflows/:name: the details of a workflow.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows/{name}",
    summary = "Read a workflow",
    description = "The active version of the package: its tasks and their dependencies, and its build status. For a package with no version in service, the first version, with its build status.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Package name, or package UUID to inspect pending/building/failed rows"),
    ),
    responses(
        (status = 200, description = "Workflow detail incl. build state", body = WorkflowDetail),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Workflow not found. Codes: `workflow_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_workflow(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => return ApiError::internal_logged("get workflow failed", &e).into_response(),
    };

    let not_found = || {
        ApiError::not_found(
            "workflow_not_found",
            format!("workflow '{}' not found", name),
        )
        .into_response()
    };
    let package_id = match package_id_of(&registry, &name).await {
        Ok(Some(id)) => id,
        Ok(None) => return not_found(),
        Err(e) => return ApiError::internal_logged("get workflow failed", &e).into_response(),
    };
    // The inspector gives the real build state of the row: pending, building
    // and failed as well as success (CLOACINA-T-0557).
    match registry.inspect_package_by_id(package_id).await {
        Ok(Some(ins)) => {
            Json(workflow_detail_of(&state, &registry, tenant_id, ins, true).await).into_response()
        }
        Ok(None) => not_found(),
        Err(e) => ApiError::internal_logged("get workflow failed", &e).into_response(),
    }
}

/// GET /tenants/:tenant_id/workflows/:name/source: a read-only view of the
/// source.
///
/// Gives the original source that the `.cloacina` archive of the package keeps
/// (CLOACINA-T-0750). `name` is a package name or a package UUID, as for
/// `get_workflow`. The source does not depend on the build state. Thus it is
/// available while a package builds, and after a failed build.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/source",
    summary = "Read the source of a workflow",
    description = "The source files of the active version, read-only.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Package name, or package UUID"),
    ),
    responses(
        (status = 200, description = "Workflow source files", body = WorkflowSourceResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Workflow not found. Codes: `workflow_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_workflow_source(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::internal_logged("get workflow source failed", &e).into_response();
        }
    };

    let package_id = match package_id_of(&registry, &name).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            return ApiError::not_found(
                "workflow_not_found",
                format!("workflow '{}' not found", name),
            )
            .into_response();
        }
        Err(e) => {
            return ApiError::internal_logged("get workflow source failed", &e).into_response();
        }
    };

    match registry.get_workflow_source(package_id).await {
        Ok(Some((metadata, files))) => Json(WorkflowSourceResponse {
            tenant_id,
            id: metadata.id.to_string(),
            package_name: metadata.package_name,
            workflow_name: metadata.workflow_name,
            version: metadata.version,
            files: files
                .into_iter()
                .map(|f| WorkflowSourceFile {
                    language: detect_source_language(&f.path),
                    path: f.path,
                    contents: f.contents,
                })
                .collect(),
        })
        .into_response(),
        Ok(None) => ApiError::not_found(
            "workflow_not_found",
            format!("workflow '{}' not found", name),
        )
        .into_response(),
        Err(e) => {
            warn!(
                "Failed to read source for workflow '{}' (tenant '{}'): {}",
                name, tenant_id, e
            );
            ApiError::internal_logged("get workflow source failed", &e).into_response()
        }
    }
}

/// The language id of a file extension, for syntax highlighting in the client.
/// `None` when the extension is unknown.
fn detect_source_language(path: &str) -> Option<String> {
    let ext = std::path::Path::new(path).extension()?.to_str()?;
    let lang = match ext {
        "rs" => "rust",
        "py" => "python",
        "pyi" => "python",
        "toml" => "toml",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "txt" => "text",
        "cfg" | "ini" => "ini",
        "sh" => "shell",
        _ => return None,
    };
    Some(lang.to_string())
}

/// DELETE /tenants/:tenant_id/workflows/:name/:version: unregisters a workflow.
#[utoipa::path(
    delete,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/{version}",
    summary = "Delete a version of a package",
    description = "Removes the version from the registry. The server refuses while the compiler builds the version, or while an execution that has not finished is pinned to it.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Package name"),
        ("version" = String, Path, description = "Package version"),
    ),
    responses(
        (status = 200, description = "The package version was removed, in any build state but `building`: its rows and stored archives", body = WorkflowDeletedResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No package of this name and version. Codes: `workflow_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The compiler is building the version, or an execution that has not finished is pinned to it. Nothing was removed. Codes: `package_building`, `package_in_use`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn delete_workflow(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name, version)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let mut registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => return ApiError::internal_logged("delete workflow failed", &e).into_response(),
    };

    // CLOACINA-T-1122: the package is looked up in every build state, and
    // the answer and the audit row follow what was removed.
    match registry.delete_package_version(&name, &version).await {
        Ok(PackageVersionDelete::NotFound) => ApiError::not_found(
            "workflow_not_found",
            format!("no package {name} version {version}"),
        )
        .into_response(),
        Ok(PackageVersionDelete::Building) => ApiError::conflict(
            "package_building",
            format!(
                "package {name} version {version} is being built; delete it when the build ends"
            ),
        )
        .into_response(),
        Ok(PackageVersionDelete::Removed { .. }) => {
            info!(
                "Deleted workflow '{}' v{} for tenant '{}'",
                name, version, tenant_id
            );
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(audit_record::actions::PACKAGE_DELETE, name.as_str())
                    .detail(serde_json::json!({ "version": version })),
            );
            Json(WorkflowDeletedResponse {
                status: "deleted".to_string(),
                package_name: name,
                version,
            })
            .into_response()
        }
        Err(e) => {
            warn!(
                "Failed to delete workflow '{}' v{} for tenant '{}': {}",
                name, version, tenant_id, e
            );
            // CLOACINA-T-1098: a version pinned by an unfinished execution
            // is 409 `package_in_use`; any other failure is internal
            // (CLOACINA-T-1122).
            match &e {
                cloacina::registry::error::RegistryError::PackageInUse { .. } => {
                    delete_error(&e).into_response()
                }
                _ => ApiError::internal_logged("delete workflow failed", &e).into_response(),
            }
        }
    }
}

/// POST /tenants/:tenant_id/workflows/:name/pause: pauses a workflow
/// (CLOACINA-T-0749).
///
/// Stops new executions of the workflow, manual and triggered, until a resume.
/// Executions in flight continue. `name` is the workflow name or the package
/// name.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/pause",
    summary = "Pause a workflow",
    description = "New executions of the workflow are refused with `409 workflow_paused` until it is resumed. Running executions go on.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow or package name"),
    ),
    responses(
        (status = 200, description = "Workflow paused", body = WorkflowPauseResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Workflow not found. Codes: `workflow_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn pause_workflow(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    set_workflow_paused(state, _auth, tenant_id, name, true).await
}

/// POST /tenants/:tenant_id/workflows/:name/resume: resumes a paused workflow
/// (CLOACINA-T-0749). The server accepts new executions again.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/resume",
    summary = "Resume a workflow",
    description = "New executions are accepted again.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Workflow or package name"),
    ),
    responses(
        (status = 200, description = "Workflow resumed", body = WorkflowPauseResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Workflow not found. Codes: `workflow_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn resume_workflow(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    set_workflow_paused(state, _auth, tenant_id, name, false).await
}

/// The shared pause and resume code of workflows (CLOACINA-T-0749).
async fn set_workflow_paused(
    state: AppState,
    _auth: AuthenticatedKey,
    tenant_id: String,
    name: String,
    pause: bool,
) -> axum::response::Response {
    let (verb, status, action) = if pause {
        ("pause", "paused", audit_record::actions::WORKFLOW_PAUSE)
    } else {
        ("resume", "resumed", audit_record::actions::WORKFLOW_RESUME)
    };
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db.clone()) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::internal_logged("set workflow paused failed", &e).into_response();
        }
    };

    match registry.set_workflow_paused(&name, pause).await {
        Ok(Some(id)) => {
            if !pause {
                // The schedules of the workflow can be due: the cron loop
                // does not count them during the pause, so it can sleep.
                wake_cron_scheduler(&state, &tenant_id, tenant_db).await;
            }
            info!(
                "workflow '{}' of tenant '{}' is {}",
                name, tenant_id, status
            );
            audit_record::note(
                Some(&tenant_id),
                AuditEvent::ok(action, name.as_str())
                    .detail(serde_json::json!({ "package_id": id.to_string() })),
            );
            Json(WorkflowPauseResponse {
                tenant_id,
                id: id.to_string(),
                name,
                status: status.to_string(),
                paused: pause,
            })
            .into_response()
        }
        Ok(None) => ApiError::not_found(
            "workflow_not_found",
            format!("workflow '{}' not found", name),
        )
        .into_response(),
        Err(e) => {
            warn!(
                "Failed to {} workflow '{}' for tenant '{}': {}",
                verb, name, tenant_id, e
            );
            ApiError::internal_logged("set workflow paused failed", &e).into_response()
        }
    }
}

/// GET /tenants/:tenant_id/workflows/:name/versions: each stored version of a
/// package (CLOACINA-T-1018).
///
/// The newest upload comes first. The list includes the active version, the
/// versions that wait for a build or whose build failed, and the replaced
/// versions. `name` is the package name. For a workflow name, the 404 names
/// the packages that hold the workflow (CLOACINA-T-1509).
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/versions",
    summary = "List the versions of a package",
    description = "Every stored version, with its build status and its source. One of them is active.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Package name"),
    ),
    responses(
        (status = 200, description = "Versions of the package, newest upload first", body = TenantListResponse<WorkflowVersionSummary>),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No package of this name exists. When a workflow has the name, the error names the packages that hold it. Codes: `workflow_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn list_workflow_versions(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name)): Path<(String, String)>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::internal_logged("list workflow versions failed", &e).into_response();
        }
    };

    match registry.list_package_versions(&name).await {
        Ok(versions) if versions.is_empty() => {
            // CLOACINA-T-1509: `name` can be a workflow name. Name the
            // packages that hold it. The registry reads the database of this
            // tenant only.
            let holders = match registry.packages_holding_workflow(&name).await {
                Ok(holders) => holders,
                Err(e) => {
                    return ApiError::internal_logged("list workflow versions failed", &e)
                        .into_response();
                }
            };
            ApiError::not_found(
                "workflow_not_found",
                versions_not_found_message(&name, &holders),
            )
            .into_response()
        }
        Ok(versions) => {
            let items: Vec<WorkflowVersionSummary> = versions
                .into_iter()
                .map(|v| WorkflowVersionSummary {
                    load_status: v.load.status(v.active).map(str::to_string),
                    load_error: v.load.load_error,
                    id: v.id.to_string(),
                    package_name: v.package_name,
                    version: v.version,
                    active: v.active,
                    superseded: v.superseded,
                    build_status: v.build_status,
                    build_error: v.build_error,
                    describe_error: v.describe_error,
                    warnings: v.warnings,
                    content_hash: v.content_hash,
                    created_at: v.created_at.to_rfc3339(),
                    compiled_at: v.compiled_at.map(|t| t.to_rfc3339()),
                    source: v.source,
                })
                .collect();
            Json(TenantListResponse::new(tenant_id, items)).into_response()
        }
        Err(e) => {
            warn!(
                "Failed to list versions of '{}' for tenant '{}': {}",
                name, tenant_id, e
            );
            ApiError::internal_logged("list workflow versions failed", &e).into_response()
        }
    }
}

/// GET /tenants/:tenant_id/workflows/:name/versions/:version: the workflow
/// detail of one version of a package, in service or not (CLOACINA-T-1576).
///
/// An execution runs on the version it started with. A client reads the tasks
/// and the docs of that version here, also after a newer version replaced it.
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}",
    summary = "Read a version of a package",
    description = "The workflow detail of one stored version: its tasks, their dependencies and docs, and its build status. The version can be active, a candidate, failed or superseded. The detail has no `priority`.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Package name"),
        ("version" = String, Path, description = "Package version"),
    ),
    responses(
        (status = 200, description = "Workflow detail of the version", body = WorkflowDetail),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No such version of the package, for example a deleted one. Codes: `workflow_version_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_workflow_version(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name, version)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::internal_logged("get workflow version failed", &e).into_response();
        }
    };

    match registry.inspect_package_version(&name, &version).await {
        Ok(Some(ins)) => {
            Json(workflow_detail_of(&state, &registry, tenant_id, ins, false).await).into_response()
        }
        Ok(None) => ApiError::not_found(
            "workflow_version_not_found",
            format!("package {name} has no version {version}"),
        )
        .into_response(),
        Err(e) => ApiError::internal_logged("get workflow version failed", &e).into_response(),
    }
}

/// The message of the 404 of the versions list (CLOACINA-T-1509). `holders`
/// are the packages that hold a workflow named `name`.
fn versions_not_found_message(name: &str, holders: &[String]) -> String {
    match holders {
        [] => format!("no package or workflow named '{name}' exists in this tenant"),
        [package] => format!(
            "no package is named '{name}'; workflow '{name}' is in package '{package}': \
             use the package name"
        ),
        _ => format!(
            "no package is named '{name}'; workflow '{name}' is in packages {}: \
             use a package name",
            holders
                .iter()
                .map(|p| format!("'{p}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// POST /tenants/:tenant_id/workflows/:name/versions/:version/activate: makes
/// an earlier built version the active version (CLOACINA-T-1018).
///
/// There is no rebuild. The stored build of that version goes back in service,
/// and it replaces the version that was active. A version that waits for a
/// build stops its wait. Executions that run already stay on the version they
/// started with. The call is idempotent for the version that is active.
#[utoipa::path(
    post,
    path = "/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate",
    summary = "Make a version active",
    description = "Makes an earlier version with a successful build the active one.",
    tag = "workflows",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("name" = String, Path, description = "Package name"),
        ("version" = String, Path, description = "Version to make active"),
    ),
    responses(
        (status = 200, description = "The version is active", body = WorkflowVersionActivatedResponse),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "No such version of the package. Codes: `workflow_version_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 409, description = "The version has no successful build. Codes: `workflow_version_not_built`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn activate_workflow_version(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, name, version)): Path<(String, String, String)>,
) -> impl IntoResponse {
    let tenant_db: cloacina::database::Database = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => {
            return ApiError::internal_logged("tenant database error", &e).into_response();
        }
    };
    let storage = UnifiedRegistryStorage::new(tenant_db.clone());
    let registry = match WorkflowRegistryImpl::new(storage, tenant_db) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::internal_logged("activate workflow version failed", &e)
                .into_response();
        }
    };

    use cloacina::registry::error::RegistryError;
    match registry.activate_package_version(&name, &version).await {
        Ok(id) => {
            info!(
                "Activated version {} of package '{}' for tenant '{}'",
                version, name, tenant_id
            );
            let detail = serde_json::json!({ "version": version, "package_id": id.to_string() });
            let event = AuditEvent::ok(audit_record::actions::PACKAGE_ACTIVATE, name.as_str());
            audit_record::note(Some(&tenant_id), event.detail(detail));
            Json(WorkflowVersionActivatedResponse {
                tenant_id,
                id: id.to_string(),
                package_name: name,
                version,
                status: "active".to_string(),
            })
            .into_response()
        }
        Err(e @ RegistryError::PackageNotFound { .. }) => {
            ApiError::not_found("workflow_version_not_found", format!("{}", e)).into_response()
        }
        Err(RegistryError::ValidationError { reason }) => {
            ApiError::conflict("workflow_version_not_built", reason).into_response()
        }
        Err(e) => {
            warn!(
                "Failed to activate version {} of '{}' for tenant '{}': {}",
                version, name, tenant_id, e
            );
            ApiError::internal_logged("activate workflow version failed", &e).into_response()
        }
    }
}

/// The answer to a failed delete. The server refuses with 409 a version that
/// an unfinished execution pins (CLOACINA-T-1098).
fn delete_error(e: &cloacina::registry::error::RegistryError) -> ApiError {
    match e {
        cloacina::registry::error::RegistryError::PackageInUse {
            package_name,
            version,
            active_count,
        } => ApiError::conflict(
            "package_in_use",
            format!(
                "version {version} of package `{package_name}` is in use: {active_count} \
                 execution(s) that have not finished run on it. Wait for them to finish, or \
                 cancel them, then delete again."
            ),
        ),
        _ => ApiError::not_found("workflow_not_found", format!("{}", e)),
    }
}

/// 413 for an upload over the server's package size limit.
fn package_too_large(size: Option<u64>, limit: u64) -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "package_too_large",
        crate::upload_limit::too_large_message(size, limit),
    )
}

/// The largest `signature` field that the upload reads. A detached signature
/// is a few hundred bytes of JSON.
const MAX_SIGNATURE_FIELD_BYTES: usize = 16 * 1024;

/// What an upload carries: the archive, and its signature if the client sent
/// one.
struct UploadFields {
    file: Vec<u8>,
    signature: Option<cloacina::security::DetachedSignature>,
}

/// Why the server cannot read the fields of an upload.
enum UploadFieldError {
    /// The body is larger than the server's limit.
    TooLarge,
    /// The request is not a multipart upload with a `file` field.
    Invalid(String),
    /// The `signature` field is not a detached signature.
    MalformedSignature(String),
}

/// Reads the `file` field and the `signature` field of a multipart upload
/// (CLOACINA-T-1062). The first field of each name counts. The two fields can
/// come in either order. The function skips other fields.
async fn extract_upload_fields(
    multipart: &mut Multipart,
) -> Result<UploadFields, UploadFieldError> {
    let mut file: Option<Vec<u8>> = None;
    let mut signature: Option<cloacina::security::DetachedSignature> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return Err(UploadFieldError::TooLarge);
            }
            Err(_) => break,
        };
        match field.name() {
            Some("file") if file.is_none() => {
                file = Some(match field.bytes().await {
                    Ok(data) => data.to_vec(),
                    Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                        return Err(UploadFieldError::TooLarge);
                    }
                    Err(e) => {
                        return Err(UploadFieldError::Invalid(format!(
                            "failed to read file: {}",
                            e
                        )));
                    }
                });
            }
            Some("signature") if signature.is_none() => {
                let bytes = match field.bytes().await {
                    Ok(data) => data,
                    Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                        return Err(UploadFieldError::TooLarge);
                    }
                    Err(e) => {
                        return Err(UploadFieldError::MalformedSignature(format!(
                            "failed to read the 'signature' field: {e}"
                        )));
                    }
                };
                if bytes.len() > MAX_SIGNATURE_FIELD_BYTES {
                    return Err(UploadFieldError::MalformedSignature(format!(
                        "the 'signature' field is {} bytes; the limit is {}",
                        bytes.len(),
                        MAX_SIGNATURE_FIELD_BYTES
                    )));
                }
                let text = std::str::from_utf8(&bytes).map_err(|_| {
                    UploadFieldError::MalformedSignature(
                        "the 'signature' field is not UTF-8 text".to_string(),
                    )
                })?;
                signature = Some(
                    cloacina::security::DetachedSignature::from_json(text).map_err(|e| {
                        UploadFieldError::MalformedSignature(format!(
                            "the 'signature' field is not a detached signature: {e}"
                        ))
                    })?,
                );
            }
            _ => {}
        }
    }
    match file {
        Some(file) => Ok(UploadFields { file, signature }),
        None => Err(UploadFieldError::Invalid(
            "no 'file' field in multipart request".to_string(),
        )),
    }
}

#[cfg(test)]
mod pending_reason_tests {
    use super::{PENDING_GRACE_S, pending_reason};

    /// CLOACINA-T-1604: a package that no compiler builds says so, and names
    /// the compiler of its tenant.
    #[test]
    fn a_package_that_waits_names_the_compiler_of_its_tenant() {
        let reason = pending_reason("acme", "pending", false, 75, false).expect("a reason");
        assert!(
            reason.contains("no compiler has built this package in 75 seconds"),
            "{reason}"
        );
        assert!(
            reason.contains("`cloacinactl compiler start --tenant-schema acme`"),
            "{reason}"
        );
        let reason = pending_reason("public", "pending", false, 600, false).expect("a reason");
        assert!(reason.contains("in 10 minutes"), "{reason}");
        assert!(reason.contains("--tenant-schema public"), "{reason}");
    }

    /// No reason before a compiler had the time to poll.
    #[test]
    fn no_reason_in_the_grace_time() {
        assert_eq!(pending_reason("acme", "pending", false, 0, false), None);
        assert_eq!(
            pending_reason("acme", "pending", false, PENDING_GRACE_S - 1, false),
            None
        );
        assert!(pending_reason("acme", "pending", false, PENDING_GRACE_S, false).is_some());
    }

    /// Only a `pending` package that a compiler can build has the reason,
    /// and only on a server that does not start the builds itself.
    #[test]
    fn no_reason_for_other_states_or_server_builds() {
        for status in ["building", "success", "failed", "skipped"] {
            assert_eq!(
                pending_reason("acme", status, false, 600, false),
                None,
                "{status}"
            );
        }
        assert_eq!(pending_reason("acme", "pending", true, 600, false), None);
        assert_eq!(pending_reason("acme", "pending", false, 600, true), None);
    }
}

#[cfg(test)]
mod delete_error_tests {
    use super::delete_error;
    use axum::http::StatusCode;
    use cloacina::registry::error::RegistryError;

    /// CLOACINA-T-1098: the server refuses with 409 and its own code a version
    /// that an unfinished execution pins.
    #[test]
    fn package_in_use_is_409_with_its_own_code() {
        let e = delete_error(&RegistryError::PackageInUse {
            package_name: "jobs".to_string(),
            version: "1.0.0".to_string(),
            active_count: 2,
        });
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(e.code, "package_in_use");
        assert!(e.message.contains("version 1.0.0 of package `jobs`"));
        assert!(e.message.contains("2 execution(s)"));
    }

    #[test]
    fn other_delete_errors_stay_workflow_not_found() {
        let e = delete_error(&RegistryError::PackageNotFound {
            package_name: "jobs".to_string(),
            version: "1.0.0".to_string(),
        });
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        assert_eq!(e.code, "workflow_not_found");
    }
}

#[cfg(test)]
mod upload_error_tests {
    use super::upload_error;
    use axum::http::StatusCode;
    use cloacina::registry::error::RegistryError;

    /// CLOACINA-T-1097: a Python package with dependencies and no valid lock file
    /// has its own code. Its message is the text of the check.
    #[test]
    fn python_dependencies_not_locked_has_its_own_code() {
        let reason = "package `demo` declares dependencies in pyproject.toml (six) and has no \
                      requirements.lock and no vendor/ folder."
            .to_string();
        let e = upload_error(&RegistryError::PythonDependenciesNotLocked {
            reason: reason.clone(),
        });
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        assert_eq!(e.code, "python_dependencies_not_locked");
        assert_eq!(e.message, reason);
    }

    #[test]
    fn other_registration_errors_stay_upload_failed() {
        let e = upload_error(&RegistryError::ValidationError {
            reason: "bad manifest".to_string(),
        });
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        assert_eq!(e.code, "upload_failed");
    }
}

#[cfg(test)]
mod versions_not_found_tests {
    use super::versions_not_found_message;

    /// CLOACINA-T-1509: two packages can hold a workflow of the same name.
    /// The message names each of them.
    #[test]
    fn a_workflow_in_two_packages_names_both() {
        let m = versions_not_found_message("etl", &["etl-a".to_string(), "etl-b".to_string()]);
        assert!(
            m.contains("workflow 'etl' is in packages 'etl-a', 'etl-b'"),
            "{m}"
        );
    }

    #[test]
    fn a_workflow_in_one_package_names_it() {
        let m = versions_not_found_message("smp_probe", &["smp-probe".to_string()]);
        assert!(
            m.contains("workflow 'smp_probe' is in package 'smp-probe'"),
            "{m}"
        );
    }

    #[test]
    fn an_unknown_name_says_no_package_or_workflow() {
        let m = versions_not_found_message("nothing", &[]);
        assert_eq!(
            m,
            "no package or workflow named 'nothing' exists in this tenant"
        );
    }
}
